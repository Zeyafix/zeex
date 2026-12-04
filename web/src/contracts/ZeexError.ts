import type { ConflictPolicy } from "./ConflictPolicy";
import type { ContextAction } from "./ContextAction";
import type { TransportSecurityMode } from "./TransportSecurityMode";

export type ZeexError = { "code": "invalid_identifier", field: string, reason: string, } | { "code": "invalid_path", path: string, reason: string, } | { "code": "not_found", path: string, } | { "code": "already_exists", path: string, } | { "code": "permission_denied", path: string, } | { "code": "conflict", path: string, policy: ConflictPolicy, } | { "code": "unsupported_action", action: ContextAction, } | { "code": "unsupported_text_extension", path: string, } | { "code": "binary_text_file", path: string, reason: string, } | { "code": "invalid_text_encoding", path: string, validUpTo: number, } | { "code": "invalid_text_window", path: string, reason: string, } | { "code": "transport_security_violation", mode: TransportSecurityMode, reason: string, } | { "code": "internal", detail: string, };
