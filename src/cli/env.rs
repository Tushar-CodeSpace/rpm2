use std::collections::BTreeMap;

use clap::Subcommand;

use crate::client;
use crate::ipc::{Request, Response};
use crate::store::RpmPaths;
use crate::ui;

use super::{parse_env_var, render_response};

#[derive(Subcommand)]
pub enum EnvAction {
    /// List environment variables for a process or instance
    #[command(visible_alias = "ls")]
    List { target: String },

    /// Set or update environment variables (KEY=VALUE ...) for an instance
    Set {
        target: String,
        #[arg(required = true, value_name = "KEY=VALUE", value_parser = parse_env_var)]
        vars: Vec<(String, String)>,
        /// Update SQLite without restarting the running process
        #[arg(long)]
        no_restart: bool,
    },

    /// Delete environment variable key(s) from SQLite for an instance
    #[command(visible_aliases = ["del", "rm", "delete"])]
    Unset {
        target: String,
        #[arg(required = true)]
        keys: Vec<String>,
        /// Update SQLite without restarting the running process
        #[arg(long)]
        no_restart: bool,
    },

    /// Clear all custom environment variables for an instance
    Clear {
        target: String,
        /// Update SQLite without restarting the running process
        #[arg(long)]
        no_restart: bool,
    },
}

pub(super) async fn handle(paths: &RpmPaths, action: EnvAction) -> Result<(), String> {
    match action {
        EnvAction::List { target } => {
            let resp = client::send_request(paths, &Request::Describe { target })
                .await
                .map_err(|e| e.to_string())?;
            match resp {
                Response::Apps { apps, .. } => {
                    ui::print_envs(&apps);
                    Ok(())
                }
                other => render_response(other),
            }
        }
        EnvAction::Set {
            target,
            vars,
            no_restart,
        } => {
            let map: BTreeMap<String, String> = vars.into_iter().collect();
            let resp = client::send_request(
                paths,
                &Request::SetEnv {
                    target,
                    vars: map,
                    restart: !no_restart,
                },
            )
            .await
            .map_err(|e| e.to_string())?;
            match resp {
                Response::Apps { apps, .. } => {
                    ui::print_envs(&apps);
                    Ok(())
                }
                other => render_response(other),
            }
        }
        EnvAction::Unset {
            target,
            keys,
            no_restart,
        } => {
            let resp = client::send_request(
                paths,
                &Request::UnsetEnv {
                    target,
                    keys,
                    restart: !no_restart,
                },
            )
            .await
            .map_err(|e| e.to_string())?;
            match resp {
                Response::Apps { apps, .. } => {
                    ui::print_envs(&apps);
                    Ok(())
                }
                other => render_response(other),
            }
        }
        EnvAction::Clear { target, no_restart } => {
            let resp = client::send_request(
                paths,
                &Request::ClearEnv {
                    target,
                    restart: !no_restart,
                },
            )
            .await
            .map_err(|e| e.to_string())?;
            match resp {
                Response::Apps { apps, .. } => {
                    ui::print_envs(&apps);
                    Ok(())
                }
                other => render_response(other),
            }
        }
    }
}
