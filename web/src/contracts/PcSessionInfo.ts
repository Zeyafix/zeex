import type { SessionId } from "./SessionId";
import type { TransportSecurityMode } from "./TransportSecurityMode";

export type PcSessionInfo = { sessionId: SessionId, clientLabel: string, transportMode: TransportSecurityMode, createdAtUnixSecs: number, lastHeartbeatUnixSecs: number, wsConnected: boolean, };
