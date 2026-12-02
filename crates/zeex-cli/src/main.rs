#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use serde_json::Value;
use zeex_core::contract_export::render_json_schema_files;
use zeex_core::{ContractVersion, CoreCommand};
use zeex_server::api::{ApiEnvelope, dispatch_command, health_snapshot};
use zeex_server::transport::TransportConfig;

#[derive(Debug, Parser)]
#[command(name = "zeex-cli", version)]
struct Cli {
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: CliCommand,
}

#[derive(Debug, Subcommand)]
enum CliCommand {
    ContractVersion,
    Schema {
        #[arg(long)]
        name: Option<String>,
    },
    TransportDefaults,
    Health,
    Dispatch {
        #[arg(long)]
        command_json: String,
    },
}

fn print_json<T: serde::Serialize>(value: &T) -> Result<(), String> {
    let encoded = serde_json::to_string_pretty(value).map_err(|error| error.to_string())?;
    println!("{encoded}");
    Ok(())
}

fn run(cli: Cli) -> Result<(), String> {
    match cli.command {
        CliCommand::ContractVersion => {
            let version = ContractVersion::current();
            if cli.json {
                print_json(&ApiEnvelope::new(version))?;
            } else {
                println!("{version}");
            }
            Ok(())
        }
        CliCommand::Schema { name } => {
            let files = render_json_schema_files().map_err(|error| error.to_string())?;
            if let Some(requested_name) = name {
                let Some(raw) = files.get(&requested_name) else {
                    return Err(format!("unknown schema: {requested_name}"));
                };
                if cli.json {
                    let parsed: Value =
                        serde_json::from_str(raw).map_err(|error| error.to_string())?;
                    print_json(&ApiEnvelope::new(parsed))?;
                } else {
                    print!("{raw}");
                }
            } else {
                let mut parsed_schemas = BTreeMap::new();
                for (schema_name, raw) in files {
                    let parsed: Value =
                        serde_json::from_str(&raw).map_err(|error| error.to_string())?;
                    parsed_schemas.insert(schema_name, parsed);
                }
                if cli.json {
                    print_json(&ApiEnvelope::new(parsed_schemas))?;
                } else {
                    print_json(&parsed_schemas)?;
                }
            }
            Ok(())
        }
        CliCommand::TransportDefaults => {
            let settings = TransportConfig::secure_default().settings;
            if cli.json {
                print_json(&ApiEnvelope::new(settings))?;
            } else {
                println!(
                    "{:?} {}:{}",
                    settings.security_mode, settings.bind_host, settings.port
                );
            }
            Ok(())
        }
        CliCommand::Health => {
            let snapshot = health_snapshot();
            if cli.json {
                print_json(&ApiEnvelope::new(snapshot))?;
            } else {
                println!("{} {}", snapshot.status, snapshot.contract_version);
            }
            Ok(())
        }
        CliCommand::Dispatch { command_json } => {
            let command: CoreCommand =
                serde_json::from_str(&command_json).map_err(|error| error.to_string())?;
            match dispatch_command(command) {
                Ok(event) => {
                    if cli.json {
                        print_json(&ApiEnvelope::new(event))?;
                    } else {
                        print_json(&event)?;
                    }
                    Ok(())
                }
                Err(error) => {
                    if cli.json {
                        let encoded = serde_json::to_string_pretty(&ApiEnvelope::new(&error))
                            .map_err(|ser_err| ser_err.to_string())?;
                        Err(encoded)
                    } else {
                        Err(error.to_string())
                    }
                }
            }
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}
