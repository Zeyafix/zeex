import type { ConflictPolicy } from "./ConflictPolicy";
import type { ContextAction } from "./ContextAction";
import type { TransportSecurityMode } from "./TransportSecurityMode";

export type ZeexError = { "code": "invalid_identifier", field: string, reason: string, } | { "code": "invalid_path", path: string, reason: string, } | { "code": "not_found", path: string, } | { "code": "already_exists", path: string, } | { "code": "permission_denied", path: string, } | { "code": "conflict", path: string, policy: ConflictPolicy, } | { "code": "unsupported_action", action: ContextAction, } | { "code": "unsupported_image_format", path: string, reason: string, } | { "code": "invalid_image_data", path: string, reason: string, } | { "code": "image_memory_limit_exceeded", path: string, requiredBytes: number, limitBytes: number, } | { "code": "transport_security_violation", mode: TransportSecurityMode, reason: string, } | { "code": "internal", detail: string, };
