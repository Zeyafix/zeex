import type { TransportSecurityMode } from "./TransportSecurityMode";

export type PcAccessTransportSettings = { securityMode: TransportSecurityMode, bindHost: string, port: number, allowHttpOverrideAcknowledged: boolean, autoResetHttpToTlsOnDisable: boolean, autoResetHttpToTlsOnNetworkChange: boolean, };
