#!/usr/bin/env python3
"""Validate docs/openapi.yaml against the frozen v1 HTTP contract.

PyYAML is installed on the CI runner only (`python -m pip install pyyaml`).
The script has no non-standard imports besides yaml and exits non-zero on any
syntax, reference, schema, or required-operation error.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path
from typing import Any
from urllib.parse import unquote

try:
    import yaml
except ImportError:  # pragma: no cover - exercised only on a runner without setup
    yaml = None  # type: ignore[assignment]

HTTP_METHODS = {
    "get",
    "put",
    "post",
    "delete",
    "options",
    "head",
    "patch",
    "trace",
}

# Section 5.3 endpoint table of 重构文档v0.1.md (v1.0): 25 /api/v1 operations
# plus the two root health probes.
REQUIRED_OPERATIONS = {
    ("GET", "/api/v1/auth/state"),
    ("POST", "/api/v1/auth/login"),
    ("PUT", "/api/v1/auth/password"),
    ("GET", "/api/v1/status"),
    ("GET", "/api/v1/config"),
    ("PUT", "/api/v1/config"),
    ("PATCH", "/api/v1/config"),
    ("POST", "/api/v1/proxy/start"),
    ("POST", "/api/v1/proxy/stop"),
    ("GET", "/api/v1/nodes"),
    ("POST", "/api/v1/nodes/resolve"),
    ("PUT", "/api/v1/nodes/current"),
    ("POST", "/api/v1/nodes/benchmark"),
    ("POST", "/api/v1/benchmark-runs"),
    ("GET", "/api/v1/benchmark-runs/latest"),
    ("GET", "/api/v1/benchmark-runs/{run_id}"),
    ("GET", "/api/v1/speed-urls"),
    ("DELETE", "/api/v1/speed-urls"),
    ("PUT", "/api/v1/speed-urls/current"),
    ("GET", "/api/v1/interfaces"),
    ("GET", "/api/v1/logs"),
    ("DELETE", "/api/v1/logs"),
    ("GET", "/api/v1/update"),
    ("POST", "/api/v1/system/reset"),
    ("GET", "/api/v1/events"),
    ("GET", "/healthz"),
    ("GET", "/readyz"),
}


class ContractValidator:
    def __init__(self, document: Any) -> None:
        self.doc = document
        self.errors: list[str] = []
        self.ref_count = 0
        self._checked_nodes: set[int] = set()

    def error(self, where: str, message: str) -> None:
        self.errors.append(f"{where}: {message}")

    def resolve_ref(self, ref: Any, where: str) -> Any:
        """Resolve an internal #/... JSON Pointer or record an error."""
        if not isinstance(ref, str) or not ref:
            self.error(where, "$ref must be a non-empty string")
            return None
        if not ref.startswith("#/"):
            self.error(where, f"only local #/... $ref is allowed, got {ref!r}")
            return None

        fragment = unquote(ref[1:])  # strip leading '#'
        current: Any = self.doc
        for raw_token in fragment.split("/")[1:]:
            token = raw_token.replace("~1", "/").replace("~0", "~")
            if isinstance(current, dict):
                if token not in current:
                    self.error(where, f"unresolved $ref {ref!r} (missing key {token!r})")
                    return None
                current = current[token]
            elif isinstance(current, list):
                try:
                    index = int(token)
                except ValueError:
                    self.error(where, f"unresolved $ref {ref!r} (non-integer index {token!r})")
                    return None
                if index < 0 or index >= len(current):
                    self.error(where, f"unresolved $ref {ref!r} (index {index} out of range)")
                    return None
                current = current[index]
            else:
                self.error(where, f"unresolved $ref {ref!r} (traversed non-container)")
                return None
        if current is None:
            self.error(where, f"$ref {ref!r} resolved to null")
            return None
        return current

    def deref(self, value: Any, where: str, expected_kind: str) -> Any:
        """Follow a chain of Reference Objects and verify the expected component kind."""
        seen: set[str] = set()
        current = value
        while isinstance(current, dict) and "$ref" in current:
            ref = current["$ref"]
            if not isinstance(ref, str) or ref in seen:
                if isinstance(ref, str):
                    self.error(where, f"circular $ref chain involving {ref!r}")
                return None
            seen.add(ref)
            current = self.resolve_ref(ref, where)
            if current is None:
                return None
        if not isinstance(current, dict):
            self.error(where, f"expected {expected_kind} object, got {type(current).__name__}")
            return None
        return current

    def check_schema(self, schema: Any, where: str) -> None:
        if not isinstance(schema, dict):
            self.error(where, "schema must be an object")
            return
        if "$ref" in schema:
            ref = schema["$ref"]
            target = self.resolve_ref(ref, where)
            if target is not None and not isinstance(target, dict):
                self.error(where, f"schema $ref {ref!r} did not resolve to an object schema")
            if isinstance(ref, str) and ref.startswith("#/components/"):
                if not ref.startswith("#/components/schemas/"):
                    self.error(where, f"schema $ref must target components.schemas, got {ref!r}")

    def check_content(self, content: Any, where: str) -> None:
        if not isinstance(content, dict) or not content:
            self.error(where, "content must be a non-empty mapping when present")
            return
        for media_type, media in content.items():
            media_where = f"{where}.{media_type}"
            if not isinstance(media, dict):
                self.error(media_where, "media type entry must be an object")
                continue
            if "schema" not in media:
                self.error(media_where, "media type entry is missing schema")
            else:
                self.check_schema(media["schema"], f"{media_where}.schema")

    def walk_refs(self, node: Any, where: str = "$") -> None:
        """Verify every $ref anywhere in the document (schemas, responses, examples, extensions)."""
        if isinstance(node, (dict, list)):
            identity = id(node)
            if identity in self._checked_nodes:
                return
            self._checked_nodes.add(identity)

        if isinstance(node, dict):
            if "$ref" in node:
                self.ref_count += 1
                self.resolve_ref(node["$ref"], f"{where}.$ref")
            for key, value in node.items():
                self.walk_refs(value, f"{where}.{key}")
        elif isinstance(node, list):
            for index, value in enumerate(node):
                self.walk_refs(value, f"{where}[{index}]")

    def validate(self) -> None:
        if not isinstance(self.doc, dict):
            self.error("$", "OpenAPI root must be a mapping")
            return

        version = self.doc.get("openapi")
        if not isinstance(version, str) or not re.fullmatch(r"3\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?", version):
            self.error("$.openapi", f"expected OpenAPI 3.x version string, got {version!r}")

        info = self.doc.get("info")
        if not isinstance(info, dict) or not isinstance(info.get("version"), str) or not info.get("version"):
            self.error("$.info", "info.version must be a non-empty string")

        components = self.doc.get("components")
        if not isinstance(components, dict):
            self.error("$.components", "components mapping is required")
        else:
            schemas = components.get("schemas")
            if not isinstance(schemas, dict) or not schemas:
                self.error("$.components.schemas", "at least one component schema is required")
            else:
                for name, schema in schemas.items():
                    self.check_schema(schema, f"$.components.schemas.{name}")

        paths = self.doc.get("paths")
        if not isinstance(paths, dict) or not paths:
            self.error("$.paths", "paths must be a non-empty mapping")
            paths = {}

        found: set[tuple[str, str]] = set()
        operation_ids: dict[str, str] = {}

        for path, item in paths.items():
            if not isinstance(path, str) or not path.startswith("/"):
                self.error(f"$.paths.{path!r}", "path keys must start with '/'")
                continue
            if not isinstance(item, dict):
                self.error(f"$.paths.{path}", "path item must be an object")
                continue

            for method, operation in item.items():
                method_lower = str(method).lower()
                if method_lower not in HTTP_METHODS:
                    continue  # summary/description/parameters/$ref and vendor extensions
                op_where = f"{method.upper()} {path}"
                found.add((method.upper(), path))
                if not isinstance(operation, dict):
                    self.error(op_where, "operation must be an object")
                    continue

                op_id = operation.get("operationId")
                if isinstance(op_id, str) and op_id:
                    if op_id in operation_ids:
                        self.error(op_where, f"duplicate operationId {op_id!r} (also at {operation_ids[op_id]})")
                    else:
                        operation_ids[op_id] = op_where

                responses = operation.get("responses")
                if not isinstance(responses, dict) or not responses:
                    self.error(op_where, "every operation must define a non-empty responses mapping")
                else:
                    for status_code, response in responses.items():
                        response_where = f"{op_where}.responses.{status_code}"
                        resolved = self.deref(response, response_where, "response")
                        if resolved is None:
                            continue
                        if "description" not in resolved:
                            self.error(response_where, "response is missing description")
                        if "content" in resolved:
                            self.check_content(resolved["content"], f"{response_where}.content")

                if "requestBody" in operation:
                    request_body = self.deref(operation["requestBody"], f"{op_where}.requestBody", "requestBody")
                    if request_body is not None and "content" in request_body:
                        self.check_content(request_body["content"], f"{op_where}.requestBody.content")

        missing = sorted(REQUIRED_OPERATIONS - found)
        if missing:
            rendered = ", ".join(f"{method} {path}" for method, path in missing)
            self.error("$.paths", f"missing required v1 contract operations: {rendered}")

        self.walk_refs(self.doc)


def parse_args(argv: list[str]) -> argparse.Namespace:
    default_spec = Path(__file__).resolve().parents[2] / "docs" / "openapi.yaml"
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("spec", nargs="?", type=Path, default=default_spec, help="OpenAPI YAML path")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)
    if yaml is None:
        print("ERROR: PyYAML is required (CI installs it with: python -m pip install pyyaml)", file=sys.stderr)
        return 2

    try:
        text = args.spec.read_text(encoding="utf-8")
        document = yaml.safe_load(text)
    except OSError as exc:
        print(f"ERROR: cannot read {args.spec}: {exc}", file=sys.stderr)
        return 2
    except UnicodeDecodeError as exc:
        print(f"ERROR: {args.spec} is not valid UTF-8: {exc}", file=sys.stderr)
        return 2
    except yaml.YAMLError as exc:
        print(f"ERROR: invalid YAML in {args.spec}: {exc}", file=sys.stderr)
        return 2

    validator = ContractValidator(document)
    try:
        validator.validate()
    except Exception as exc:  # defensive: validator bugs must fail CI rather than pass silently
        print(f"ERROR: unexpected OpenAPI validator failure: {type(exc).__name__}: {exc}", file=sys.stderr)
        return 3

    if validator.errors:
        for message in validator.errors:
            single_line = " ".join(message.splitlines())
            print(f"::error::{single_line}", file=sys.stderr)
        print(f"ERROR: OpenAPI validation failed with {len(validator.errors)} error(s)", file=sys.stderr)
        return 1

    path_count = len(document["paths"])
    print(
        "OpenAPI contract verified: "
        f"OpenAPI {document['openapi']}, {path_count} paths, "
        f"{len(REQUIRED_OPERATIONS)} required operations present, "
        f"{len(document['components']['schemas'])} schemas, "
        f"{validator.ref_count} local $refs resolved"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
