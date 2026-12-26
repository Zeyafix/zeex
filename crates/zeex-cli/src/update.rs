use clap::{Args, ValueEnum};
use serde::Serialize;
use zeex_client::update::{UpdateClient, UpdateClientConfig};
use zeex_core::{
    APP_VERSION, DEFAULT_RELEASES_URL, GITHUB_REPOSITORY, UpdatePlatform, format_asset_size,
    format_release_date,
};
use zeex_protocol::ApiEnvelope;

use crate::{format_cli_error, print_json};

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum CliUpdatePlatform {
    Android,
    Windows,
}

impl From<CliUpdatePlatform> for UpdatePlatform {
    fn from(value: CliUpdatePlatform) -> Self {
        match value {
            CliUpdatePlatform::Android => Self::AndroidArm,
            CliUpdatePlatform::Windows => Self::WindowsX64,
        }
    }
}

#[derive(Args)]
pub(crate) struct UpdateCheckArgs {
    #[arg(long, value_enum)]
    pub(crate) platform: Option<CliUpdatePlatform>,
    #[arg(long)]
    pub(crate) current_version: Option<String>,
    #[arg(long)]
    pub(crate) releases_url: Option<String>,
    #[arg(long, hide = true)]
    pub(crate) allow_insecure_local_http: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct VersionInfoPayload {
    version: &'static str,
    platform: &'static str,
    repository: &'static str,
    releases_url: &'static str,
}

pub(crate) fn run_version(json_mode: bool) -> Result<(), String> {
    let platform = UpdatePlatform::current().map_or("host", UpdatePlatform::label);
    let payload = VersionInfoPayload {
        version: APP_VERSION,
        platform,
        repository: GITHUB_REPOSITORY,
        releases_url: DEFAULT_RELEASES_URL,
    };
    if json_mode {
        print_json(&ApiEnvelope::new(payload))?;
    } else {
        println!("ZeEx v{} ({platform})", payload.version);
    }
    Ok(())
}

pub(crate) fn run_update_check(args: UpdateCheckArgs, json_mode: bool) -> Result<(), String> {
    let platform = args
        .platform
        .map(UpdatePlatform::from)
        .or_else(UpdatePlatform::current)
        .unwrap_or(UpdatePlatform::WindowsX64);
    let current_version = args
        .current_version
        .unwrap_or_else(|| APP_VERSION.to_owned());
    let releases_url = args
        .releases_url
        .unwrap_or_else(|| DEFAULT_RELEASES_URL.to_owned());
    let config = UpdateClientConfig {
        releases_url,
        allow_local_http: args.allow_insecure_local_http,
        ..UpdateClientConfig::default()
    };
    let client = UpdateClient::new(config)
        .map_err(|err| format_cli_error("update_client_error", &err.to_string(), json_mode))?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| format_cli_error("runtime_error", &err.to_string(), json_mode))?;
    let report = runtime
        .block_on(client.check_for_update(&current_version, platform))
        .map_err(|err| format_cli_error("update_check_failed", &err.to_string(), json_mode))?;

    if json_mode {
        print_json(&ApiEnvelope::new(report))?;
    } else {
        println!("{}", report.message);
        if let Some(release) = &report.release {
            let date = format_release_date(release.published_at.as_deref());
            let size = format_asset_size(release.asset.size_bytes);
            if date.is_empty() {
                println!(
                    "Release v{} · {} ({size})",
                    release.version, release.asset.name
                );
            } else {
                println!(
                    "Release v{} · {date} · {} ({size})",
                    release.version, release.asset.name
                );
            }
            let notes = release.changelog.render_plain();
            if !notes.is_empty() {
                println!("\n{notes}");
            }
        }
    }
    Ok(())
}
