use std::net::{IpAddr, Ipv4Addr};

use zeex_core::{PcAccessTransportSettings, TransportSecurityMode, ZeexError};
use zeex_server::auth::{AuthError, PairingChallengeKind, PcAuthManager};
use zeex_server::server::PcAccessServer;
use zeex_server::transport::{NetworkIdentity, TransportController, TransportError};

use crate::support::{TempTestDir, TestResult, pair_session_via_qr};

#[test]
fn controller_enforces_http_acknowledgement_and_auto_reset_on_disable() -> TestResult {
    let temp = TempTestDir::create("zeex-controller-disable")?;
    let mut controller = TransportController::with_state_dir(temp.path())?;
    let mut auth = PcAuthManager::new();
    let now = PcAccessServer::now_unix_secs();

    assert!(!controller.is_enabled());
    assert_eq!(controller.effective_mode(), TransportSecurityMode::Tls);
    assert!(controller.settings().auto_reset_http_to_tls_on_disable);
    assert!(
        controller
            .settings()
            .auto_reset_http_to_tls_on_network_change
    );
    assert!(controller.server_config().is_none());

    let home_network = NetworkIdentity::new(
        "wifi:home",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20))],
    )?;
    let enabled_tls = controller.enable(home_network.clone(), &mut auth)?;
    assert!(enabled_tls.enabled);
    assert_eq!(enabled_tls.effective_mode, TransportSecurityMode::Tls);
    assert!(!enabled_tls.revoked_http_sessions);
    assert_eq!(enabled_tls.revoked_http_session_ids.len(), 0);
    assert!(enabled_tls.certificate_reissued);
    assert!(enabled_tls.leaf_fingerprint_sha256.is_some());
    assert!(controller.server_config().is_some());

    let unacknowledged_http = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("192.168.1.20"),
        port: 8080,
        allow_http_override_acknowledged: false,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: true,
    };
    assert!(matches!(
        controller.update_settings(unacknowledged_http.clone(), &mut auth),
        Err(TransportError::Core(
            ZeexError::TransportSecurityViolation {
                mode: TransportSecurityMode::HttpTrustedNetwork,
                ..
            }
        ))
    ));
    assert_eq!(controller.effective_mode(), TransportSecurityMode::Tls);

    let http_auto_reset = PcAccessTransportSettings {
        allow_http_override_acknowledged: true,
        ..unacknowledged_http
    };
    let switched_to_http = controller.update_settings(http_auto_reset, &mut auth)?;
    assert!(switched_to_http.enabled);
    assert_eq!(
        switched_to_http.effective_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );
    assert!(!switched_to_http.revoked_http_sessions);
    assert!(controller.server_config().is_none());

    let http_session = pair_session_via_qr(
        &mut auth,
        "HTTP Disable Client",
        TransportSecurityMode::HttpTrustedNetwork,
        now,
    )?;
    assert!(
        auth.authenticate_bearer(&http_session.bearer_token, now)
            .is_ok()
    );

    let disabled_with_reset = controller.disable(&mut auth);
    assert!(!disabled_with_reset.enabled);
    assert_eq!(
        disabled_with_reset.effective_mode,
        TransportSecurityMode::Tls
    );
    assert!(
        !disabled_with_reset
            .settings
            .allow_http_override_acknowledged
    );
    assert!(disabled_with_reset.revoked_http_sessions);
    assert_eq!(
        disabled_with_reset.revoked_http_session_ids,
        vec![http_session.summary.session_id]
    );
    assert_eq!(
        auth.authenticate_bearer(&http_session.bearer_token, now),
        Err(AuthError::UnauthorizedSession)
    );

    Ok(())
}

#[test]
fn controller_preserves_http_when_disable_auto_reset_is_off_and_supports_reset_default()
-> TestResult {
    let temp = TempTestDir::create("zeex-controller-disable-opt-out")?;
    let mut controller = TransportController::with_state_dir(temp.path())?;
    let mut auth = PcAuthManager::new();
    let now = PcAccessServer::now_unix_secs();
    let home_network = NetworkIdentity::new(
        "wifi:home",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20))],
    )?;

    let http_without_disable_reset = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("192.168.1.20"),
        port: 8080,
        allow_http_override_acknowledged: true,
        auto_reset_http_to_tls_on_disable: false,
        auto_reset_http_to_tls_on_network_change: true,
    };
    let updated_before_enable =
        controller.update_settings(http_without_disable_reset, &mut auth)?;
    assert!(!updated_before_enable.enabled);
    assert_eq!(
        updated_before_enable.effective_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );

    let reenabled_http = controller.enable(home_network.clone(), &mut auth)?;
    assert!(reenabled_http.enabled);
    assert_eq!(
        reenabled_http.effective_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );
    assert!(!reenabled_http.revoked_http_sessions);

    let http_before_disable = pair_session_via_qr(
        &mut auth,
        "HTTP Opt-Out Client",
        TransportSecurityMode::HttpTrustedNetwork,
        now,
    )?;
    let disabled_keeping_http = controller.disable(&mut auth);
    assert!(!disabled_keeping_http.enabled);
    assert_eq!(
        disabled_keeping_http.effective_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );
    assert!(
        disabled_keeping_http
            .settings
            .allow_http_override_acknowledged
    );
    assert!(disabled_keeping_http.revoked_http_sessions);
    assert_eq!(
        disabled_keeping_http.revoked_http_session_ids,
        vec![http_before_disable.summary.session_id]
    );
    assert_eq!(
        auth.authenticate_bearer(&http_before_disable.bearer_token, now),
        Err(AuthError::UnauthorizedSession)
    );

    let reenabled_same_network = controller.enable(home_network, &mut auth)?;
    assert_eq!(
        reenabled_same_network.effective_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );

    let http_before_reset = pair_session_via_qr(
        &mut auth,
        "HTTP Before Reset",
        TransportSecurityMode::HttpTrustedNetwork,
        now,
    )?;
    let reset_transition = controller.reset_to_secure_default(&mut auth)?;
    assert_eq!(reset_transition.effective_mode, TransportSecurityMode::Tls);
    assert!(reset_transition.revoked_http_sessions);
    assert_eq!(
        reset_transition.revoked_http_session_ids,
        vec![http_before_reset.summary.session_id]
    );
    assert!(reset_transition.leaf_fingerprint_sha256.is_some());
    assert!(controller.server_config().is_some());
    assert_eq!(
        auth.authenticate_bearer(&http_before_reset.bearer_token, now),
        Err(AuthError::UnauthorizedSession)
    );

    Ok(())
}

fn assert_same_ip_reset_and_opt_out_netchange(
    controller: &mut TransportController,
    auth: &mut PcAuthManager,
    now: u64,
) -> TestResult {
    let same_ip_other_ssid = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("10.0.5.99"),
        port: 8080,
        allow_http_override_acknowledged: true,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: true,
    };
    let _ = controller.update_settings(same_ip_other_ssid, auth)?;
    let hotel_http_session = pair_session_via_qr(
        auth,
        "Hotel HTTP Client",
        TransportSecurityMode::HttpTrustedNetwork,
        now,
    )?;
    let hotel_same_ip =
        NetworkIdentity::new("wifi:hotel", vec![IpAddr::V4(Ipv4Addr::new(10, 0, 5, 99))])?;
    let hotel_reset = controller.on_network_changed(hotel_same_ip, auth)?;
    assert_eq!(hotel_reset.effective_mode, TransportSecurityMode::Tls);
    assert!(!hotel_reset.settings.allow_http_override_acknowledged);
    assert!(hotel_reset.revoked_http_sessions);
    assert_eq!(
        hotel_reset.revoked_http_session_ids,
        vec![hotel_http_session.summary.session_id]
    );
    assert_eq!(
        auth.authenticate_bearer(&hotel_http_session.bearer_token, now),
        Err(AuthError::UnauthorizedSession)
    );
    assert!(hotel_reset.certificate_reissued);

    let sticky_http = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("10.0.5.99"),
        port: 8080,
        allow_http_override_acknowledged: true,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: false,
    };
    let _ = controller.update_settings(sticky_http, auth)?;
    let sticky_session = pair_session_via_qr(
        auth,
        "Sticky HTTP Client",
        TransportSecurityMode::HttpTrustedNetwork,
        now,
    )?;
    let office_network = NetworkIdentity::new(
        "wifi:office",
        vec![IpAddr::V4(Ipv4Addr::new(172, 16, 0, 12))],
    )?;
    let stayed_http = controller.on_network_changed(office_network, auth)?;
    assert_eq!(
        stayed_http.effective_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );
    assert!(!stayed_http.revoked_http_sessions);
    assert!(!stayed_http.certificate_reissued);
    assert!(
        auth.authenticate_bearer(&sticky_session.bearer_token, now)
            .is_ok()
    );
    Ok(())
}

#[test]
fn controller_auto_resets_http_to_tls_and_reissues_leaf_on_network_change() -> TestResult {
    let temp = TempTestDir::create("zeex-controller-netchange")?;
    let mut controller = TransportController::with_state_dir(temp.path())?;
    let mut auth = PcAuthManager::new();
    let now = PcAccessServer::now_unix_secs();

    let home_network = NetworkIdentity::new(
        "wifi:home",
        vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 30))],
    )?;
    let initial = controller.enable(home_network, &mut auth)?;
    let initial_fingerprint = initial
        .leaf_fingerprint_sha256
        .ok_or("expected initial TLS leaf fingerprint")?;

    let http_settings = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("192.168.1.30"),
        port: 8080,
        allow_http_override_acknowledged: true,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: true,
    };
    let _ = controller.update_settings(http_settings, &mut auth)?;
    assert_eq!(
        controller.effective_mode(),
        TransportSecurityMode::HttpTrustedNetwork
    );

    let http_session = pair_session_via_qr(
        &mut auth,
        "HTTP Roaming Client",
        TransportSecurityMode::HttpTrustedNetwork,
        now,
    )?;
    assert!(
        auth.authenticate_bearer(&http_session.bearer_token, now)
            .is_ok()
    );

    let cafe_network =
        NetworkIdentity::new("wifi:cafe", vec![IpAddr::V4(Ipv4Addr::new(10, 0, 5, 14))])?;
    let changed = controller.on_network_changed(cafe_network.clone(), &mut auth)?;
    assert!(changed.enabled);
    assert_eq!(changed.effective_mode, TransportSecurityMode::Tls);
    assert!(!changed.settings.allow_http_override_acknowledged);
    assert!(changed.revoked_http_sessions);
    assert_eq!(
        changed.revoked_http_session_ids,
        vec![http_session.summary.session_id]
    );
    assert_eq!(
        auth.authenticate_bearer(&http_session.bearer_token, now),
        Err(AuthError::UnauthorizedSession)
    );
    assert!(changed.certificate_reissued);
    let cafe_fingerprint = changed
        .leaf_fingerprint_sha256
        .ok_or("expected reissued TLS leaf fingerprint after network change")?;
    assert_ne!(cafe_fingerprint, initial_fingerprint);
    assert!(controller.server_config().is_some());

    let duplicate_callback = controller.on_network_changed(cafe_network, &mut auth)?;
    assert!(!duplicate_callback.revoked_http_sessions);
    assert!(!duplicate_callback.certificate_reissued);
    assert_eq!(
        duplicate_callback.leaf_fingerprint_sha256.as_deref(),
        Some(cafe_fingerprint.as_str())
    );

    let dhcp_ip_change =
        NetworkIdentity::new("wifi:cafe", vec![IpAddr::V4(Ipv4Addr::new(10, 0, 5, 99))])?;
    let reissued_on_ip_change = controller.on_network_changed(dhcp_ip_change, &mut auth)?;
    assert!(!reissued_on_ip_change.revoked_http_sessions);
    assert!(reissued_on_ip_change.certificate_reissued);
    let dhcp_fingerprint = reissued_on_ip_change
        .leaf_fingerprint_sha256
        .ok_or("expected reissued TLS leaf fingerprint after IP change")?;
    assert_ne!(dhcp_fingerprint, cafe_fingerprint);

    assert_same_ip_reset_and_opt_out_netchange(&mut controller, &mut auth, now)
}

fn assert_controller_same_key_add_remove_reset(
    controller: &mut TransportController,
    auth: &mut PcAuthManager,
    now: u64,
) -> TestResult {
    let base_ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 50));
    let extra_ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 51));
    let http_auto_reset = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("127.0.0.1"),
        port: 8080,
        allow_http_override_acknowledged: true,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: true,
    };

    let _ = controller.update_settings(http_auto_reset.clone(), auth)?;
    let added_ip_session = pair_session_via_qr(
        auth,
        "Added IP HTTP Client",
        TransportSecurityMode::HttpTrustedNetwork,
        now,
    )?;
    let added_reset = controller.on_network_changed(
        NetworkIdentity::new("wifi:home", vec![base_ip, extra_ip])?,
        auth,
    )?;
    assert_eq!(added_reset.effective_mode, TransportSecurityMode::Tls);
    assert!(added_reset.revoked_http_sessions);
    assert_eq!(
        added_reset.revoked_http_session_ids,
        vec![added_ip_session.summary.session_id]
    );
    assert!(added_reset.certificate_reissued);

    let _ = controller.update_settings(http_auto_reset, auth)?;
    let removed_ip_session = pair_session_via_qr(
        auth,
        "Removed IP HTTP Client",
        TransportSecurityMode::HttpTrustedNetwork,
        now,
    )?;
    let removed_reset =
        controller.on_network_changed(NetworkIdentity::new("wifi:home", vec![base_ip])?, auth)?;
    assert_eq!(removed_reset.effective_mode, TransportSecurityMode::Tls);
    assert!(removed_reset.revoked_http_sessions);
    assert_eq!(
        removed_reset.revoked_http_session_ids,
        vec![removed_ip_session.summary.session_id]
    );
    assert!(removed_reset.certificate_reissued);
    Ok(())
}

fn assert_controller_same_key_reenable_and_opt_out(
    controller: &mut TransportController,
    auth: &mut PcAuthManager,
    now: u64,
) -> TestResult {
    let base_ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 50));
    let extra_ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 51));
    let keep_on_disable_http = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("127.0.0.1"),
        port: 8080,
        allow_http_override_acknowledged: true,
        auto_reset_http_to_tls_on_disable: false,
        auto_reset_http_to_tls_on_network_change: true,
    };
    let _ = controller.update_settings(keep_on_disable_http, auth)?;
    let _ = controller.disable(auth);
    let reenabled_same_ips = controller.enable(
        NetworkIdentity::new("wifi:home", vec![base_ip, base_ip])?,
        auth,
    )?;
    assert_eq!(
        reenabled_same_ips.effective_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );
    let _ = controller.disable(auth);
    let reenabled_changed_ip =
        controller.enable(NetworkIdentity::new("wifi:home", vec![extra_ip])?, auth)?;
    assert_eq!(
        reenabled_changed_ip.effective_mode,
        TransportSecurityMode::Tls
    );
    assert!(
        !reenabled_changed_ip
            .settings
            .allow_http_override_acknowledged
    );
    assert!(reenabled_changed_ip.revoked_http_sessions);
    assert!(reenabled_changed_ip.certificate_reissued);

    let opt_out_http = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("127.0.0.1"),
        port: 8080,
        allow_http_override_acknowledged: true,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: false,
    };
    let _ = controller.update_settings(opt_out_http, auth)?;
    let opt_out_session = pair_session_via_qr(
        auth,
        "Opt-Out Same-Key HTTP Client",
        TransportSecurityMode::HttpTrustedNetwork,
        now,
    )?;
    let opt_out_change =
        controller.on_network_changed(NetworkIdentity::new("wifi:home", vec![base_ip])?, auth)?;
    assert_eq!(
        opt_out_change.effective_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );
    assert!(!opt_out_change.revoked_http_sessions);
    assert!(!opt_out_change.certificate_reissued);
    assert!(
        auth.authenticate_bearer(&opt_out_session.bearer_token, now)
            .is_ok()
    );
    let updated_policy = controller.perimeter_policy()?;
    updated_policy.validate_host_header(Some("10.0.0.50:8080"))?;
    assert!(
        updated_policy
            .validate_host_header(Some("10.0.0.51:8080"))
            .is_err()
    );
    Ok(())
}

#[test]
fn controller_auto_resets_http_on_same_key_ip_change_and_ignores_duplicate_ip_sets() -> TestResult {
    let temp = TempTestDir::create("zeex-controller-same-key-ip")?;
    let mut controller = TransportController::with_state_dir(temp.path())?;
    let mut auth = PcAuthManager::new();
    let now = PcAccessServer::now_unix_secs();

    let ip_v4 = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50));
    let ip_v6 = "fd12:3456::50".parse::<IpAddr>()?;
    let initial = controller.enable(
        NetworkIdentity::new("wifi:home", vec![ip_v4, ip_v6])?,
        &mut auth,
    )?;
    let initial_fingerprint = initial
        .leaf_fingerprint_sha256
        .ok_or("expected initial TLS leaf fingerprint")?;

    let http_settings = PcAccessTransportSettings {
        security_mode: TransportSecurityMode::HttpTrustedNetwork,
        bind_host: String::from("127.0.0.1"),
        port: 8080,
        allow_http_override_acknowledged: true,
        auto_reset_http_to_tls_on_disable: true,
        auto_reset_http_to_tls_on_network_change: true,
    };
    let _ = controller.update_settings(http_settings, &mut auth)?;

    let http_session = pair_session_via_qr(
        &mut auth,
        "Same-Key HTTP Client",
        TransportSecurityMode::HttpTrustedNetwork,
        now,
    )?;
    let http_bound = auth.bind_ws_connection(&http_session.bearer_token, now)?;
    let download_token = auth.issue_download_token(
        &http_session.bearer_token,
        &http_bound.ws_binding_token,
        "docs/a.txt",
        false,
        now,
    )?;
    let pending_qr = auth.create_pairing_challenge(
        "127.0.0.1",
        PairingChallengeKind::Qr,
        "Same-Key Pending QR",
        TransportSecurityMode::HttpTrustedNetwork,
        None,
        None,
        now,
    )?;

    let duplicate = controller.on_network_changed(
        NetworkIdentity::new("wifi:home", vec![ip_v6, ip_v4, ip_v4])?,
        &mut auth,
    )?;
    assert_eq!(
        duplicate.effective_mode,
        TransportSecurityMode::HttpTrustedNetwork
    );
    assert!(duplicate.settings.allow_http_override_acknowledged);
    assert!(!duplicate.revoked_http_sessions);
    assert_eq!(duplicate.revoked_http_session_ids.len(), 0);
    assert!(!duplicate.certificate_reissued);
    assert!(
        auth.authenticate_bearer(&http_session.bearer_token, now)
            .is_ok()
    );

    let new_ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 50));
    let changed = controller
        .on_network_changed(NetworkIdentity::new("wifi:home", vec![new_ip])?, &mut auth)?;
    assert_eq!(changed.effective_mode, TransportSecurityMode::Tls);
    assert!(!changed.settings.allow_http_override_acknowledged);
    assert!(changed.revoked_http_sessions);
    assert_eq!(
        changed.revoked_http_session_ids,
        vec![http_session.summary.session_id]
    );
    assert!(changed.certificate_reissued);
    let new_fingerprint = changed
        .leaf_fingerprint_sha256
        .ok_or("expected reissued TLS leaf fingerprint after same-key IP change")?;
    assert_ne!(new_fingerprint, initial_fingerprint);
    assert!(controller.server_config().is_some());
    assert_eq!(
        auth.authenticate_bearer(&http_session.bearer_token, now),
        Err(AuthError::UnauthorizedSession)
    );
    assert_eq!(
        auth.consume_download_token(&download_token.token, "docs/a.txt", false, now),
        Err(AuthError::InvalidDownloadToken)
    );
    assert_eq!(
        auth.claim_pairing_challenge(
            "127.0.0.1",
            &pending_qr.challenge_id,
            &pending_qr.claim_secret,
            now
        ),
        Err(AuthError::ChallengeNotFound)
    );

    assert_controller_same_key_add_remove_reset(&mut controller, &mut auth, now)?;
    assert_controller_same_key_reenable_and_opt_out(&mut controller, &mut auth, now)
}
