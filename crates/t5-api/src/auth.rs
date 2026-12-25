//! argon2id 口令校验、HS256 JWT、登录限速与改密密钥轮换。

use crate::dto::LoginResult;
use crate::error::ApiError;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use axum::http::{header, HeaderMap};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use hmac::{Hmac, Mac};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::collections::HashMap;
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use tokio::sync::Mutex;

type HmacSha256 = Hmac<Sha256>;

const INITIAL_PASSWORD_LEN: usize = 16;
const MAX_FAILURES: u32 = 5;
const LOCK_BASE_SECS: u64 = 60;
const LOCK_MAX_SECS: u64 = 900;
pub const MIN_PASSWORD_LEN: usize = 8;
pub const MAX_PASSWORD_LEN: usize = 128;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Claims {
    pub sub: String,
    pub iat: u64,
    pub exp: u64,
    #[serde(default)]
    pub pwd: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TokenHeader {
    alg: String,
    typ: String,
}

/// 认证缓存快照（不含明文密码）。
#[derive(Debug, Clone)]
pub struct WebAuthSnapshot {
    pub username: String,
    pub password_hash: String,
    pub jwt_secret: String,
    pub must_change_password: bool,
    pub token_ttl_hours: u64,
}

/// 需要原子持久化到 `[web]` 的字段。
#[derive(Debug, Clone)]
pub struct WebAuthUpdate {
    pub password_hash: String,
    pub jwt_secret: String,
    pub must_change_password: bool,
}

pub type PersistFuture = Pin<Box<dyn Future<Output = Result<(), ApiError>> + Send>>;
/// 持久化回调：由服务装配层绑定到 Controller 的统一持久化入口（共享文件锁）。
pub type PersistAuthFn = Arc<dyn Fn(WebAuthUpdate) -> PersistFuture + Send + Sync>;

struct AuthCache {
    username: String,
    password_hash: String,
    jwt_secret: Vec<u8>,
    must_change_password: bool,
    token_ttl_hours: u64,
}

#[derive(Clone, Copy)]
struct FailRecord {
    count: u32,
    lock_level: u32,
    until: u64,
}

pub struct Authenticator {
    cache: RwLock<AuthCache>,
    failures: Mutex<HashMap<IpAddr, FailRecord>>,
    change_lock: Mutex<()>,
    persist: PersistAuthFn,
}

impl Authenticator {
    pub fn new(snapshot: WebAuthSnapshot, persist: PersistAuthFn) -> Arc<Self> {
        Arc::new(Self {
            cache: RwLock::new(AuthCache {
                username: snapshot.username,
                password_hash: snapshot.password_hash,
                jwt_secret: snapshot.jwt_secret.into_bytes(),
                must_change_password: snapshot.must_change_password,
                token_ttl_hours: snapshot.token_ttl_hours,
            }),
            failures: Mutex::new(HashMap::new()),
            change_lock: Mutex::new(()),
            persist,
        })
    }

    pub fn username(&self) -> String {
        self.read_cache().username.clone()
    }

    pub fn must_change_password(&self) -> bool {
        self.read_cache().must_change_password
    }

    fn read_cache(&self) -> std::sync::RwLockReadGuard<'_, AuthCache> {
        self.cache.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write_cache(&self) -> std::sync::RwLockWriteGuard<'_, AuthCache> {
        self.cache.write().unwrap_or_else(|e| e.into_inner())
    }

    pub fn issue(&self, username: &str, must_change: bool, ttl_secs: u64) -> String {
        let now = now_secs();
        let claims = Claims {
            sub: username.to_string(),
            iat: now,
            exp: now.saturating_add(ttl_secs.max(60)),
            pwd: must_change,
        };
        let secret = self.read_cache().jwt_secret.clone();
        sign_with_secret(&secret, &claims)
    }

    pub fn verify(&self, token: &str) -> Option<Claims> {
        let secret = self.read_cache().jwt_secret.clone();
        verify_with_secret(&secret, token, now_secs())
    }

    pub async fn login(
        &self,
        ip: IpAddr,
        username: &str,
        password: &str,
    ) -> Result<LoginResult, ApiError> {
        let retry = self.locked_secs(ip).await;
        if retry > 0 {
            return Err(ApiError::rate_limited(retry));
        }
        if username.trim().is_empty() || password.is_empty() {
            return Err(ApiError::validation("用户名与密码不能为空"));
        }

        let (expected_user, phc, ttl, username_out, snapshot_secret) = {
            let c = self.read_cache();
            (
                c.username.clone(),
                c.password_hash.clone(),
                ttl_secs(c.token_ttl_hours),
                c.username.clone(),
                c.jwt_secret.clone(),
            )
        };

        let username_owned = username.to_string();
        let password = password.to_string();
        let phc_for_verify = phc.clone();
        let verified = tokio::task::spawn_blocking(move || {
            let user_ok = constant_eq(username_owned.trim(), expected_user.trim());
            let pass_ok = verify_password(&password, &phc_for_verify);
            user_ok & pass_ok
        })
        .await
        .unwrap_or(false);

        if !verified {
            self.record_failure(ip).await;
            return Err(ApiError::invalid_credentials());
        }

        // 与改密串行化：Argon2 校验期间若已发生改密（hash 或密钥变化），拒绝签发旧密码的 token，
        // 且此分支绝不清空失败计数。保持 change_lock -> failures 锁序（无 std cache 锁时操作 failures）。
        let _change_guard = self.change_lock.lock().await;
        let (token, must_change_now) = {
            let c = self.read_cache();
            if c.password_hash != phc || c.jwt_secret != snapshot_secret {
                return Err(ApiError::invalid_credentials());
            }
            let now = now_secs();
            let claims = Claims {
                sub: username_out.clone(),
                iat: now,
                exp: now.saturating_add(ttl.max(60)),
                pwd: c.must_change_password,
            };
            (sign_with_secret(&c.jwt_secret, &claims), c.must_change_password)
        };
        self.failures.lock().await.remove(&ip);
        Ok(LoginResult {
            token,
            username: username_out,
            must_change_password: must_change_now,
            expires_in: ttl,
        })
    }

    /// 改密：先通过统一入口持久化新散列与新 JWT 密钥，成功后更新缓存并签发新令牌。
    pub async fn change_password(
        &self,
        claims: &Claims,
        new_password: &str,
    ) -> Result<LoginResult, ApiError> {
        validate_new_password(new_password)?;
        // 串行化“持久化 + 缓存更新”，防止并发改密出现磁盘与缓存逆序提交。
        let _guard = self.change_lock.lock().await;
        let hash = hash_password_async(new_password.to_string()).await?;
        let new_secret = random_secret();

        (self.persist)(WebAuthUpdate {
            password_hash: hash.clone(),
            jwt_secret: new_secret.clone(),
            must_change_password: false,
        })
        .await?;

        let (username_out, ttl) = {
            let mut cache = self.write_cache();
            cache.password_hash = hash;
            cache.jwt_secret = new_secret.as_bytes().to_vec();
            cache.must_change_password = false;
            (cache.username.clone(), ttl_secs(cache.token_ttl_hours))
        };
        self.failures.lock().await.clear();

        let now = now_secs();
        let token = sign_with_secret(
            new_secret.as_bytes(),
            &Claims {
                sub: claims.sub.clone(),
                iat: now,
                exp: now.saturating_add(ttl.max(60)),
                pwd: false,
            },
        );
        Ok(LoginResult {
            token,
            username: username_out,
            must_change_password: false,
            expires_in: ttl,
        })
    }

    async fn locked_secs(&self, ip: IpAddr) -> u64 {
        let now = now_secs();
        let guard = self.failures.lock().await;
        match guard.get(&ip) {
            Some(rec) if rec.until > now => (rec.until - now).max(1),
            _ => 0,
        }
    }

    async fn record_failure(&self, ip: IpAddr) {
        let now = now_secs();
        let mut guard = self.failures.lock().await;
        let rec = guard.entry(ip).or_insert(FailRecord {
            count: 0,
            lock_level: 0,
            until: 0,
        });
        // 已生效的锁定不被并发在途失败重复延长。
        if rec.until > now {
            return;
        }
        // 仅在一段已完成的锁定结束后重置计数；未锁定的连续失败必须累加。
        if rec.until != 0 && rec.until <= now {
            rec.count = 0;
            rec.until = 0;
        }
        rec.count += 1;
        if rec.count >= MAX_FAILURES {
            let secs = LOCK_BASE_SECS
                .saturating_mul(1u64 << rec.lock_level.min(10))
                .min(LOCK_MAX_SECS);
            rec.until = now + secs;
            rec.lock_level = (rec.lock_level + 1).min(10);
            rec.count = MAX_FAILURES;
        }
    }
}

pub fn bearer_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let mut parts = raw.split_whitespace();
    let scheme = parts.next()?;
    let token = parts.next()?;
    if parts.next().is_some() || !scheme.eq_ignore_ascii_case("bearer") || token.is_empty() {
        return None;
    }
    Some(token.to_string())
}

pub fn validate_new_password(password: &str) -> Result<(), ApiError> {
    let chars = password.chars().count();
    if !(MIN_PASSWORD_LEN..=MAX_PASSWORD_LEN).contains(&chars) {
        return Err(ApiError::validation("新密码长度必须在 8-128 之间"));
    }
    if password.chars().all(|c| c.is_ascii_digit()) {
        return Err(ApiError::validation("新密码不能是纯数字"));
    }
    Ok(())
}

fn ttl_secs(hours: u64) -> u64 {
    hours.clamp(1, 24 * 30) * 3600
}

pub fn hash_password(password: &str) -> Result<String, ApiError> {
    let salt = SaltString::encode_b64(&random_bytes(16))
        .map_err(|_| ApiError::internal("生成随机盐失败"))?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|_| ApiError::internal("口令散列失败"))
}

pub async fn hash_password_async(password: String) -> Result<String, ApiError> {
    tokio::task::spawn_blocking(move || hash_password(&password))
        .await
        .map_err(|_| ApiError::internal("口令散列任务失败"))?
}

pub fn verify_password(password: &str, phc: &str) -> bool {
    if phc.trim().is_empty() {
        return false;
    }
    match PasswordHash::new(phc) {
        Ok(parsed) => Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok(),
        Err(_) => false,
    }
}

pub fn random_secret() -> String {
    URL_SAFE_NO_PAD.encode(random_bytes(32))
}

pub fn random_password() -> String {
    // 16 位来自 56 字符字母表：约 93 bit 熵，不含易混淆字符，无分隔符。
    const ALPHABET: &[u8] = b"abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut rng = rand::thread_rng();
    let mut out = String::with_capacity(INITIAL_PASSWORD_LEN);
    for _ in 0..INITIAL_PASSWORD_LEN {
        let idx = (rng.next_u32() as usize) % ALPHABET.len();
        out.push(ALPHABET[idx] as char);
    }
    out
}

fn random_bytes(len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len];
    rand::thread_rng().fill_bytes(&mut buf);
    buf
}

fn constant_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.as_bytes().iter().zip(b.as_bytes().iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn sign_with_secret(secret: &[u8], claims: &Claims) -> String {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
    let payload = serde_json::to_vec(claims)
        .map(|v| URL_SAFE_NO_PAD.encode(v))
        .unwrap_or_default();
    let signing_input = format!("{header}.{payload}");
    let mut mac = HmacSha256::new_from_slice(secret).expect("HMAC accepts any key length");
    mac.update(signing_input.as_bytes());
    let sig = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    format!("{signing_input}.{sig}")
}

fn verify_with_secret(secret: &[u8], token: &str, now: u64) -> Option<Claims> {
    let mut parts = token.split('.');
    let (header_b64, payload_b64, sig_b64) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let header_bytes = URL_SAFE_NO_PAD.decode(header_b64).ok()?;
    let header: TokenHeader = serde_json::from_slice(&header_bytes).ok()?;
    if header.alg != "HS256" || header.typ != "JWT" {
        return None;
    }

    let raw_sig = URL_SAFE_NO_PAD.decode(sig_b64).ok()?;
    let mut mac = HmacSha256::new_from_slice(secret).ok()?;
    mac.update(format!("{header_b64}.{payload_b64}").as_bytes());
    mac.verify_slice(&raw_sig).ok()?;

    let payload = URL_SAFE_NO_PAD.decode(payload_b64).ok()?;
    let claims: Claims = serde_json::from_slice(&payload).ok()?;
    if claims.exp <= now {
        return None;
    }
    Some(claims)
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn test_auth(
        store: Arc<std::sync::Mutex<Vec<WebAuthUpdate>>>,
        fail_next: Arc<AtomicBool>,
    ) -> Arc<Authenticator> {
        let snapshot = WebAuthSnapshot {
            username: "admin".into(),
            password_hash: hash_password("InitialPass99").unwrap(),
            jwt_secret: random_secret(),
            must_change_password: true,
            token_ttl_hours: 24,
        };
        let persist: PersistAuthFn = Arc::new(move |update| {
            let store = store.clone();
            let fail_next = fail_next.clone();
            Box::pin(async move {
                if fail_next.swap(false, Ordering::SeqCst) {
                    return Err(ApiError::internal("config_save_failed"));
                }
                store.lock().unwrap().push(update);
                Ok(())
            })
        });
        Authenticator::new(snapshot, persist)
    }

    #[tokio::test]
    async fn password_hash_and_new_password_rules() {
        assert!(validate_new_password("Abcd1234").is_ok());
        assert!(validate_new_password("12345678").is_err());
        assert!(validate_new_password("short1").is_err());
        assert!(validate_new_password(&"a".repeat(129)).is_err());
        let phc = hash_password("InitialPass99").unwrap();
        assert!(phc.starts_with("$argon2id$"));
        assert!(verify_password("InitialPass99", &phc));
        assert!(!verify_password("wrong", &phc));
    }

    #[tokio::test]
    async fn login_lockout_and_429_retry_after() {
        let auth = test_auth(Arc::default(), Arc::new(AtomicBool::new(false)));
        let ip: IpAddr = "203.0.113.5".parse().unwrap();
        for _ in 0..4 {
            let err = auth.login(ip, "admin", "bad").await.unwrap_err();
            assert_eq!(err.status, axum::http::StatusCode::UNAUTHORIZED);
            assert_eq!(err.code, "invalid_credentials");
        }
        // 第 5 次错误触发锁定，但本次仍返回凭据错误
        let fifth = auth.login(ip, "admin", "bad").await.unwrap_err();
        assert_eq!(fifth.code, "invalid_credentials");
        let sixth = auth.login(ip, "admin", "InitialPass99").await.unwrap_err();
        assert_eq!(sixth.status, axum::http::StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(sixth.code, "rate_limited");
        assert!(sixth.retry_after.unwrap() >= 1);

        // 其他来源 IP 不受影响
        let ok = auth
            .login("198.51.100.2".parse().unwrap(), "admin", "InitialPass99")
            .await
            .unwrap();
        assert!(ok.must_change_password);
        assert_eq!(ok.expires_in, 86400);
        let claims = auth.verify(&ok.token).unwrap();
        assert!(claims.pwd);
    }

    #[tokio::test]
    async fn change_password_rotates_secret_and_invalidates_old_tokens() {
        let store = Arc::new(std::sync::Mutex::new(Vec::new()));
        let fail_next = Arc::new(AtomicBool::new(false));
        let auth = test_auth(store.clone(), fail_next.clone());
        let old_login = auth
            .login("127.0.0.1".parse().unwrap(), "admin", "InitialPass99")
            .await
            .unwrap();
        let old_claims = auth.verify(&old_login.token).unwrap();

        // 保存失败时缓存不变
        fail_next.store(true, Ordering::SeqCst);
        let err = auth
            .change_password(&old_claims, "NewSecretPass1")
            .await
            .unwrap_err();
        assert_eq!(err.status, axum::http::StatusCode::INTERNAL_SERVER_ERROR);
        assert!(auth.verify(&old_login.token).is_some());
        assert!(auth.must_change_password());

        let changed = auth
            .change_password(&old_claims, "NewSecretPass1")
            .await
            .unwrap();
        assert!(!changed.must_change_password);
        assert!(auth.verify(&old_login.token).is_none(), "旧密钥签发的 token 必须失效");
        assert!(auth.verify(&changed.token).is_some());
        assert_eq!(store.lock().unwrap().len(), 1);
        assert!(!store.lock().unwrap()[0].password_hash.contains("NewSecretPass1"));

        assert!(auth
            .login("127.0.0.1".parse().unwrap(), "admin", "InitialPass99")
            .await
            .is_err());
        assert!(auth
            .login("127.0.0.1".parse().unwrap(), "admin", "NewSecretPass1")
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn concurrent_failures_and_password_changes_are_linearized() {
        let auth = test_auth(Arc::default(), Arc::new(AtomicBool::new(false)));
        let ip: IpAddr = "203.0.113.50".parse().unwrap();
        for _ in 0..4 {
            assert!(auth.login(ip, "admin", "bad").await.is_err());
        }
        let mut handles = Vec::new();
        for _ in 0..20 {
            let auth = auth.clone();
            handles.push(tokio::spawn(async move {
                let _ = auth.login(ip, "admin", "bad").await;
            }));
        }
        for h in handles {
            h.await.unwrap();
        }
        {
            let guard = auth.failures.lock().await;
            let rec = guard.get(&ip).unwrap();
            assert_eq!(rec.lock_level, 1, "并发在途失败不得重复翻倍锁定");
            assert!(rec.until.saturating_sub(now_secs()) <= 60);
        }

        let store = Arc::new(std::sync::Mutex::new(Vec::new()));
        let auth = test_auth(store.clone(), Arc::new(AtomicBool::new(false)));
        let claims = Claims {
            sub: "admin".into(),
            iat: now_secs(),
            exp: now_secs() + 3600,
            pwd: true,
        };
        let candidates = [
            "ConcurrentPass0!".to_string(),
            "ConcurrentPass1!".to_string(),
            "ConcurrentPass2!".to_string(),
            "ConcurrentPass3!".to_string(),
        ];
        let mut handles = Vec::new();
        for pw in &candidates {
            let auth = auth.clone();
            let claims = claims.clone();
            let pw = pw.clone();
            handles.push(tokio::spawn(async move {
                auth.change_password(&claims, &pw).await
            }));
        }
        for h in handles {
            h.await.unwrap().unwrap();
        }
        let last_hash = store.lock().unwrap().last().unwrap().password_hash.clone();
        assert_eq!(auth.read_cache().password_hash, last_hash, "磁盘最后写入必须与缓存一致");
        let winning = candidates
            .iter()
            .find(|pw| verify_password(pw, &last_hash))
            .expect("恰好一个新密码应匹配最终散列");
        assert!(auth
            .login("198.51.100.77".parse().unwrap(), "admin", winning)
            .await
            .is_ok());
        for pw in candidates.iter().filter(|p| *p != winning) {
            assert!(!verify_password(pw, &last_hash));
        }

        // 原样密码语义：合法首尾空格保留，不 trim
        let auth2 = test_auth(Arc::default(), Arc::new(AtomicBool::new(false)));
        let old_login = auth2
            .login("127.0.0.1".parse().unwrap(), "admin", "InitialPass99")
            .await
            .unwrap();
        let c2 = auth2.verify(&old_login.token).unwrap();
        auth2.change_password(&c2, "  Pass1234  ").await.unwrap();
        assert!(auth2
            .login("198.51.100.78".parse().unwrap(), "admin", "  Pass1234  ")
            .await
            .is_ok());
        let trimmed_err = auth2
            .login("198.51.100.79".parse().unwrap(), "admin", "Pass1234")
            .await
            .unwrap_err();
        assert_eq!(trimmed_err.code, "invalid_credentials");
    }

    #[tokio::test]
    async fn concurrent_logins_and_password_changes_lock_order_smoke() {
        let store = Arc::new(std::sync::Mutex::new(Vec::new()));
        let auth = test_auth(store, Arc::new(AtomicBool::new(false)));
        let target_ip: IpAddr = "198.51.100.200".parse().unwrap();

        let run = async {
            let mut tasks = Vec::new();
            // 同一来源 IP 持续错误登录（跨改密窗口），不应死锁或破坏计数不变量
            for _ in 0..8 {
                let auth = auth.clone();
                tasks.push(tokio::spawn(async move {
                    for _ in 0..3 {
                        let _ = auth.login(target_ip, "admin", "bad-password").await;
                    }
                }));
            }
            // 并发改密（每次 claims 无锁直接调认证器串行入口）
            for i in 0..3 {
                let auth = auth.clone();
                let claims = Claims {
                    sub: "admin".into(),
                    iat: now_secs(),
                    exp: now_secs() + 3600,
                    pwd: false,
                };
                let pw = format!("RotatePass{i}!");
                tasks.push(tokio::spawn(async move {
                    let _ = auth.change_password(&claims, &pw).await;
                }));
            }
            for t in tasks {
                t.await.unwrap();
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(30), run)
            .await
            .expect("并发登录/改密不得发生锁死");

        {
            let guard = auth.failures.lock().await;
            if let Some(rec) = guard.get(&target_ip) {
                assert!(rec.count <= MAX_FAILURES, "失败计数不得无界增长：{}", rec.count);
            }
        }
        // 找到最后一次持久化对应的密码，确认缓存/磁盘一致且可正常登录
        let final_phc = auth.read_cache().password_hash.clone();
        let candidates = ["RotatePass0!", "RotatePass1!", "RotatePass2!"];
        let winner = candidates.iter().find(|p| verify_password(p, &final_phc)).unwrap();
        assert!(auth
            .login("198.51.100.201".parse().unwrap(), "admin", *winner)
            .await
            .is_ok());
    }

    #[test]
    fn jwt_rejects_wrong_alg_and_tamper() {
        let secret = b"test-secret";
        let claims = Claims {
            sub: "admin".into(),
            iat: now_secs(),
            exp: now_secs() + 3600,
            pwd: false,
        };
        let token = sign_with_secret(secret, &claims);
        assert!(verify_with_secret(secret, &token, now_secs()).is_some());
        assert!(verify_with_secret(b"other", &token, now_secs()).is_none());
        // alg=none 头部必须拒绝
        let mut alg_none = URL_SAFE_NO_PAD.encode(br#"{"alg":"none","typ":"JWT"}"#);
        alg_none.push_str(&token[URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#).len()..]);
        assert!(verify_with_secret(secret, &alg_none, now_secs()).is_none());
    }

    #[test]
    fn random_password_is_16_chars_and_varies() {
        let a = random_password();
        let b = random_password();
        assert_eq!(a.chars().count(), 16);
        assert_ne!(a, b);
        assert!(validate_new_password(&a).is_ok() || a.chars().all(|c| c.is_ascii_digit()));
    }
}
