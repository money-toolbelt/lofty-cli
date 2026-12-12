//! `lofty` — piekstra-family CLI for the Lofty (lofty.ai) marketplace SDK API.
//!
//! Conforms to piekstra-cli/1. The SDK surface (`/public/v1/*`) is the primary
//! target; the internal platform API stays reachable via `api --internal`.
//!
//! Every command that touches an account takes the required global `--profile <NAME>`
//! (cli-common DESIGN.md §2.5): there is no default profile. Commands that need no account
//! run without it: `--help`, `--version`, `info`, `profiles`, `config path|show` and
//! `config set|unset base_url`, `catalog`, `api --internal`, `self-update`, `completions`,
//! and `mcp --list-tools|--new-token` (a running `mcp` takes `--profile`, or `--key-from-env <VAR>`).

mod catalog;
mod client;
mod commands;
mod config;
mod mcp;
mod profile;

use clap::{CommandFactory, Parser, Subcommand};
use clap_complete::Shell;
use pk_cli_auth::{AuthStatus, LoginArgs, LogoutArgs, SetCredentialArgs};
use pk_cli_config::profile::command::ProfilesCommand;
use pk_cli_config::profile::{ProfileArg, ProfileName};
use pk_cli_config::ConfigStore;
use pk_cli_core::info::{AuthInfo, CliInfo};
use pk_cli_core::transport::require_secure_url;
use pk_cli_core::{output, CliError, CommonArgs};
use pk_cli_selfupdate::{SelfUpdateArgs, Updater};

use client::LoftyClient;
use commands::{
    account, amm, api, catalog as catalog_cmd, orders, properties, quote, rewards, Ctx,
};
use config::Config;
use mcp::{LiveSource, LoftyTools};
use profile::Keys;

pub(crate) const BIN: &str = "lofty";
const REPO: &str = "money-toolbelt/lofty-cli";

/// Lofty marketplace from the command line — market data, order books,
/// LP-reward programs, and (with a trading key) limit orders and AMM swaps.
#[derive(Parser, Debug)]
#[command(name = BIN, version, about, long_about = None)]
struct Cli {
    #[command(flatten)]
    common: CommonArgs,

    #[command(flatten)]
    profile: ProfileArg,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// API-key management and session status, for one --profile.
    #[command(subcommand)]
    Auth(AuthCmd),
    /// The profiles (one Lofty account each) this CLI keeps: list, add, rename, remove,
    /// adopt, and what earlier ones left (leftovers). Needs no --profile.
    #[command(subcommand)]
    Profiles(ProfilesCommand),
    /// Non-secret settings.
    #[command(subcommand)]
    Config(ConfigCmd),
    /// Marketplace properties: listings, order books, trades.
    #[command(subcommand)]
    Properties(properties::Cmd),
    /// Your limit orders: list, inspect, place, cancel.
    #[command(subcommand)]
    Orders(orders::Cmd),
    /// Your account: balance, positions, trade history.
    #[command(subcommand)]
    Account(account::Cmd),
    /// LP-reward (market-making) programs and payout history.
    #[command(subcommand)]
    Rewards(rewards::Cmd),
    /// AMM pools, quotes, and swaps.
    #[command(subcommand)]
    Amm(amm::Cmd),
    /// Safe primitives for moving a resting two-sided quote (dry run by default).
    #[command(subcommand)]
    Quote(quote::Cmd),
    /// Raw API passthrough (SDK surface; --internal for the website API, which needs no
    /// --profile).
    Api(api::Args),
    /// The observed internal platform endpoint inventory. Needs no --profile.
    Catalog(catalog_cmd::Args),
    /// Serve four read-only tools to Claude over MCP: your account, orders and trades,
    /// and one property's market.
    ///
    /// For Claude Code (`claude mcp add lofty -- lofty --profile <NAME> mcp`), Claude
    /// Desktop (`lofty mcp --key-from-env LOFTY_API_KEY`) and any MCP client. With --http, on
    /// 127.0.0.1 behind a bearer token, for your own Cloudflare Worker (see README). No tool
    /// can place or cancel an order or swap.
    Mcp(McpCmd),
    /// Update to the latest release from GitHub.
    SelfUpdate(SelfUpdateArgs),
    /// Print a shell completion script.
    Completions { shell: Shell },
    /// Machine-readable capability discovery (cli-info/v1).
    Info,
}

/// `lofty mcp`: the shared MCP flags, and the account it serves when it is not a profile.
#[derive(clap::Args, Debug)]
struct McpCmd {
    #[command(flatten)]
    mcp: pk_cli_mcp::McpArgs,

    /// Serve the account of the API key in this environment variable instead of a
    /// --profile, e.g. `--key-from-env LOFTY_API_KEY` (how the Claude Desktop extension
    /// passes the key its user typed in). No variable is read unless named here.
    #[arg(long, value_name = "VAR", conflicts_with_all = ["list_tools", "new_token"])]
    key_from_env: Option<String>,
}

#[derive(Subcommand, Debug)]
enum AuthCmd {
    /// Store the profile's Lofty API key (verified live first).
    Login(LoginArgs),
    /// Report credential state (auth-status/v1).
    Status,
    /// Clear the session; --forget also removes the profile's API key and username, and the
    /// connector's bearer token when no other key is left.
    Logout(LogoutArgs),
    /// Store a key without verifying it, for rotation / headless setup.
    SetCredential(SetCredentialArgs),
}

#[derive(Subcommand, Debug)]
enum ConfigCmd {
    /// Print the resolved config file path.
    Path,
    /// Show the effective configuration.
    Show,
    /// Set a config key: base_url (every profile), or username (the --profile's).
    Set { key: String, value: String },
    /// Remove a config key.
    Unset { key: String },
}

fn main() {
    let cli = Cli::parse();
    if let Err(e) = run(&cli) {
        std::process::exit(output::fail(&e, cli.common.json));
    }
}

/// Whether `command` acts on an account, and so needs `--profile` before it runs.
fn needs_profile(command: &Command) -> bool {
    match command {
        Command::Auth(_)
        | Command::Properties(_)
        | Command::Orders(_)
        | Command::Account(_)
        | Command::Rewards(_)
        | Command::Amm(_)
        | Command::Quote(_) => true,
        // `--internal` sends no credential.
        Command::Api(args) => !args.internal,
        Command::Config(ConfigCmd::Set { key, .. } | ConfigCmd::Unset { key }) => key == "username",
        Command::Config(ConfigCmd::Path | ConfigCmd::Show)
        | Command::Profiles(_)
        | Command::Catalog(_)
        | Command::Mcp(_)
        | Command::SelfUpdate(_)
        | Command::Completions { .. }
        | Command::Info => false,
    }
}

fn run(cli: &Cli) -> Result<(), CliError> {
    let store = ConfigStore::new(BIN);
    // Before the config is read: listing the tools reads no file and no credential,
    // and a running server reads both on each call, so a later `auth login` or
    // `config set` applies and a malformed file is one tool's error, not no server.
    if let Command::Mcp(cmd) = &cli.command {
        // The account is named at the start, so a server never comes up on a guess.
        let account = mcp::Account::at_start(
            cli.profile.profile.as_deref(),
            cmd.key_from_env.as_deref(),
            !(cmd.mcp.list_tools || cmd.mcp.new_token),
            || Ok(store.load::<Config>()?.profiles),
            std::env::var(mcp::KEY_VAR).is_ok_and(|v| !v.trim().is_empty()),
        )?;
        return pk_cli_mcp::run(&cmd.mcp, LoftyTools::new(LiveSource::new(store, account)?));
    }
    let cfg: Config = store.load()?;
    // First, before any keychain or network work: an account command names its profile.
    let profile = if needs_profile(&cli.command) {
        Some(cli.profile.require(&cfg.profiles, BIN)?)
    } else {
        None
    };
    let ctx = Ctx {
        common: &cli.common,
        cfg: &cfg,
        profile: profile.as_ref(),
    };

    match &cli.command {
        Command::Auth(cmd) => {
            let profile = profile.as_ref().expect("auth needs a profile");
            auth(cli, cmd, &store, &cfg, profile)
        }
        Command::Profiles(cmd) => {
            let keys = Keys::for_binary()?;
            let host = profile::Host {
                store: &store,
                keys: &keys,
            };
            profile::run(cmd, &host, &cli.common)
        }
        Command::Config(cmd) => config_cmd(cli, cmd, &store, profile.as_ref()),
        Command::Properties(cmd) => properties::run(&ctx, cmd),
        Command::Orders(cmd) => orders::run(&ctx, cmd),
        Command::Account(cmd) => account::run(&ctx, cmd),
        Command::Rewards(cmd) => rewards::run(&ctx, cmd),
        Command::Amm(cmd) => amm::run(&ctx, cmd),
        Command::Quote(cmd) => quote::run(&ctx, cmd),
        Command::Api(args) => api::run(&ctx, args),
        Command::Catalog(args) => catalog_cmd::run(&ctx, args),
        Command::Mcp(_) => unreachable!("served before the config is read"),
        Command::SelfUpdate(args) => Updater {
            repo: REPO.into(),
            binary: BIN.into(),
            target: env!("BUILD_TARGET").into(),
            current: env!("CARGO_PKG_VERSION").into(),
        }
        .run_noting(
            args,
            cli.common.json,
            cli.common.quiet,
            &pk_cli_mcp::restart_note(BIN),
        ),
        Command::Completions { shell } => {
            clap_complete::generate(*shell, &mut Cli::command(), BIN, &mut std::io::stdout());
            Ok(())
        }
        Command::Info => {
            let info = CliInfo::new(
                BIN,
                env!("CARGO_PKG_VERSION"),
                &format!("https://github.com/{REPO}"),
                AuthInfo {
                    required: true,
                    method: "password".into(),
                    login_hint: Some(format!("{BIN} --profile <NAME> auth login")),
                },
                &[
                    "properties",
                    "orders",
                    "account",
                    "rewards",
                    "amm",
                    "quote",
                    "api",
                    "catalog",
                    "mcp",
                ],
            );
            output::json(&serde_json::to_value(&info).unwrap());
            Ok(())
        }
    }
}

fn auth(
    cli: &Cli,
    cmd: &AuthCmd,
    store: &ConfigStore,
    cfg: &Config,
    profile: &ProfileName,
) -> Result<(), CliError> {
    let keys = Keys::for_binary()?;
    // The profile by where its key is kept, so a rename meanwhile changes nothing and one of
    // the same name added meanwhile is never taken for it.
    let stored = cfg.profiles.stored(profile)?;
    let slot = profile::slot(&stored);
    let already = || -> CliError {
        CliError::Usage(format!(
            "profile `{profile}` has an API key stored already; pass --overwrite to replace it"
        ))
    };
    match cmd {
        AuthCmd::Login(args) => {
            // Not read: one that does not decrypt is there all the same, and replaceable.
            if !args.overwrite && keys.holds(&slot)? {
                return Err(already());
            }
            if !args.no_verify {
                // The key goes to this host, so refuse it before asking for the key.
                require_secure_url(&cfg.base_url())?;
            }
            keys.before_signin(&stored)?;
            let prompt = if args.non_interactive {
                None
            } else {
                Some("Lofty API key (lofty_live_…)")
            };
            let secret = args.source.read(prompt)?;
            if !looks_like_key(secret.expose()) {
                return Err(CliError::Usage(
                    "that doesn't look like a Lofty API key (expected lofty_live_… or lofty_test_…)"
                        .into(),
                ));
            }
            if !args.no_verify {
                let client = LoftyClient::with_key(cfg, secret.expose())?;
                client.get("/public/v1/account/balance", &[])?;
                if !cli.common.quiet {
                    eprintln!("key verified against /account/balance");
                }
            }
            profile::store_key(store, &keys, &stored, &secret)?;
            if !cli.common.quiet {
                eprintln!("API key stored for profile `{profile}`");
            }
            Ok(())
        }
        AuthCmd::Status => {
            let held = keys.of(&stored)?.is_some();
            let mut status = AuthStatus::new(true, held, pk_cli_auth::AuthMethod::Password);
            status.username = profile::username(cfg, profile)?;
            status.credential_in_keychain = Some(held);
            status.emit(cli.common.json);
            Ok(())
        }
        AuthCmd::Logout(args) => {
            if args.forget {
                let done = profile::forget(store, &keys, &stored)?;
                if !cli.common.quiet {
                    eprintln!(
                        "API key and settings of profile `{profile}` {}; \
                         `{BIN} profiles remove {profile}` removes the name too",
                        if done.key_removed {
                            "removed"
                        } else {
                            "cleared (no key was stored)"
                        }
                    );
                    if done.kept_for.is_empty() {
                        eprintln!("{}", pk_cli_mcp::forget_note(BIN, done.token_removed));
                    } else {
                        eprintln!(
                            "the `{BIN} mcp --http` token was kept, since a key is left: {}. To revoke \
                             the connector's access now, run `{BIN} mcp --new-token --overwrite` \
                             and restart the server",
                            done.kept_for.join(", ")
                        );
                    }
                }
            } else if !cli.common.quiet {
                eprintln!("nothing session-scoped to clear (API keys are stateless); use --forget to remove this profile's key (the connector token goes with the last key)");
            }
            Ok(())
        }
        AuthCmd::SetCredential(args) => {
            // Not read: one that does not decrypt is there all the same, and replaceable.
            if !args.overwrite && keys.holds(&slot)? {
                return Err(already());
            }
            keys.before_signin(&stored)?;
            let secret = args.source.read(None)?;
            profile::store_key(store, &keys, &stored, &secret)?;
            if !cli.common.quiet {
                eprintln!("API key stored for profile `{profile}`");
            }
            Ok(())
        }
    }
}

pub(crate) fn looks_like_key(s: &str) -> bool {
    let rest = s
        .strip_prefix("lofty_live_")
        .or_else(|| s.strip_prefix("lofty_test_"));
    matches!(rest, Some(r) if r.len() >= 32 && r.chars().all(|c| c.is_ascii_alphanumeric()))
}

fn config_cmd(
    cli: &Cli,
    cmd: &ConfigCmd,
    store: &ConfigStore,
    profile: Option<&ProfileName>,
) -> Result<(), CliError> {
    // `username` is the profile's own; dispatch has required --profile for it.
    let set = |key: &str, value: Option<String>| {
        profile::update(store, |cfg| match key {
            "base_url" => {
                cfg.base_url = value;
                Ok(())
            }
            "username" => {
                profile::set_username(cfg, profile.expect("username needs a profile"), value)
            }
            other => Err(unknown_key(other)),
        })
    };
    match cmd {
        ConfigCmd::Path => {
            println!("{}", store.path()?.display());
            Ok(())
        }
        ConfigCmd::Show => {
            let cfg: Config = store.load()?;
            let v = serde_json::to_value(&cfg).unwrap_or_default();
            if cli.common.json {
                output::json(&v);
            } else {
                output::render(&v);
            }
            Ok(())
        }
        ConfigCmd::Set { key, value } => {
            if key == "base_url" {
                require_secure_url(value)?;
            }
            set(key, Some(value.clone()))
        }
        ConfigCmd::Unset { key } => set(key, None),
    }
}

fn unknown_key(key: &str) -> CliError {
    CliError::Usage(format!(
        "unknown config key `{key}` (known: {})",
        config::KNOWN_KEYS.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_shape_validation() {
        assert!(looks_like_key(&format!("lofty_live_{}", "a".repeat(32))));
        assert!(looks_like_key(&format!("lofty_test_{}", "B2c".repeat(11))));
        assert!(!looks_like_key("lofty_live_short"));
        assert!(!looks_like_key(&format!("sk_live_{}", "a".repeat(32))));
        assert!(!looks_like_key(&format!("lofty_live_{}!", "a".repeat(31))));
    }
}
