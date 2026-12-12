//! Offline surface tests: flags, exit codes, and the JSON output contract.
//! No network; nothing here touches the live API. Each run gets a home of its own, so the
//! owner's config is never read, and a keychain service of its own.

use std::path::PathBuf;

use assert_cmd::Command;
use predicates::prelude::*;

/// A home directory of the test's own, removed when it ends.
struct Home(PathBuf);

impl Home {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("lofty-surface-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Home(dir)
    }

    /// A home whose config has the profiles `home` and `work`.
    fn with_profiles(tag: &str) -> Self {
        let home = Self::new(tag);
        let dir = home.0.join("lofty");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("config.json"),
            r#"{"profiles": {"home": {}, "work": {}}}"#,
        )
        .unwrap();
        home
    }

    fn lofty(&self) -> Command {
        let mut c = Command::cargo_bin("lofty").unwrap();
        c.env("XDG_CONFIG_HOME", &self.0)
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0)
            .env("LOFTY_KEYCHAIN_SERVICE", "lofty-cli-surface-test")
            .env_remove("LOFTY_API_KEY");
        c
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn lofty() -> Command {
    // Leaked on purpose: a command outlives this helper, and the directory is tiny.
    let home = Box::leak(Box::new(Home::new(&format!(
        "{:?}",
        std::thread::current().id()
    ))));
    home.lofty()
}

fn json_of(out: &assert_cmd::assert::Assert) -> serde_json::Value {
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    serde_json::from_str(&stdout).expect("stdout is JSON")
}

#[test]
fn an_account_command_without_profile_exits_2_listing_the_profiles() {
    let home = Home::with_profiles("missing");
    for args in [
        &["--json", "rewards", "programs"][..],
        &["--json", "orders", "list"],
        &["--json", "account", "balance"],
        &["--json", "account", "positions"],
        &[
            "--json",
            "properties",
            "orderbook",
            "01SAMPLEPROP00000000000001",
        ],
        &["--json", "properties", "list"],
        &["--json", "auth", "status"],
        &["--json", "api", "GET", "/public/v1/account/balance"],
        &["--json", "config", "set", "username", "someone"],
    ] {
        let out = home.lofty().args(args).assert().code(2);
        let v = json_of(&out);
        assert_eq!(v["error"]["code"], "usage", "{args:?}");
        let m = v["error"]["message"].as_str().unwrap();
        assert!(m.contains("--profile <NAME>"), "{args:?}: {m}");
        assert!(m.contains("home, work"), "{args:?}: {m}");
    }
}

/// The forms lofty-pm runs or prints. With `--profile`, `auth status --json` answers with
/// `authenticated` and exit 0 whether or not a key is stored, and the property reads get
/// past the flags to the missing key (exit 3). Without it each is exit 2.
#[test]
fn the_forms_lofty_pm_uses_take_profile_first_and_json_last() {
    let home = Home::with_profiles("lofty-pm");
    let status = ["auth", "status", "--json"];
    let out = home
        .lofty()
        .args(["--profile", "work"])
        .args(status)
        .assert()
        .success();
    let v = json_of(&out);
    assert_eq!(v["schema"], "auth-status/v1");
    assert_eq!(v["authenticated"], false);
    home.lofty().args(status).assert().code(2);

    for read in [
        &["properties", "list", "--json"][..],
        &["properties", "get", "01SAMPLEPROP00000000000001", "--json"],
    ] {
        let out = home
            .lofty()
            .args(["--profile", "work"])
            .args(read)
            .assert()
            .code(3);
        assert_eq!(json_of(&out)["error"]["code"], "auth", "{read:?}");
        home.lofty().args(read).assert().code(2);
    }
}

/// Adding a profile beside an earlier sign-in nobody has named says how to name it.
#[test]
fn profiles_add_points_at_an_unadopted_earlier_sign_in() {
    let home = Home::new("unadopted");
    let dir = home.0.join("lofty");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("config.json"),
        r#"{"username": "owner@example.com"}"#,
    )
    .unwrap();
    home.lofty()
        .args(["profiles", "add", "work"])
        .assert()
        .success()
        .stderr(predicate::str::contains("profiles adopt <NAME>"));
    Home::new("nothing-earlier")
        .lofty()
        .args(["profiles", "add", "work"])
        .assert()
        .success()
        .stderr(predicate::str::contains("adopt").not());
}

/// Commands writing the config at the same time all land.
#[test]
fn concurrent_config_writes_all_land() {
    let home = Home::new("concurrent");
    let names: Vec<String> = (0..8).map(|n| format!("p{n}")).collect();
    std::thread::scope(|s| {
        for name in &names {
            let mut add = home.lofty();
            s.spawn(move || add.args(["profiles", "add", name]).assert().success());
        }
    });
    let out = home
        .lofty()
        .args(["--json", "profiles", "list"])
        .assert()
        .success();
    assert_eq!(json_of(&out)["profiles"].as_array().unwrap().len(), 8);
}

#[test]
fn an_unknown_profile_exits_2() {
    let home = Home::with_profiles("unknown");
    home.lofty()
        .args(["--profile", "nobody", "rewards", "programs"])
        .assert()
        .code(2);
}

#[test]
fn with_no_profiles_the_remedy_names_profiles_add() {
    let home = Home::new("none");
    home.lofty()
        .args(["account", "balance"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("profiles add"))
        .stderr(predicate::str::contains("profiles adopt"));
}

#[test]
fn commands_that_need_no_account_run_without_profile() {
    let home = Home::with_profiles("exempt");
    for args in [
        &["--version"][..],
        &["--help"],
        &["info"],
        &["--json", "profiles", "list"],
        &["--json", "catalog", "--group", "lp-rewards"],
        &["config", "path"],
        &["--json", "config", "show"],
        &["completions", "zsh"],
        &["mcp", "--list-tools"],
    ] {
        home.lofty().args(args).assert().success();
    }
    // `api --internal` sends no key: it reaches its own refusal of a plain-http URL (before
    // any network), not the missing-profile error.
    home.lofty()
        .args(["api", "--internal", "GET", "http://api.example.invalid/x"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("only https is allowed"));
}

#[test]
fn profiles_add_list_rename_remove() {
    let home = Home::new("crud");
    let names = || {
        let out = home
            .lofty()
            .args(["--json", "profiles", "list"])
            .assert()
            .success();
        let v = json_of(&out);
        assert_eq!(v["schema"], "profile-list/v1");
        v["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["name"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    assert!(names().is_empty());
    let out = home
        .lofty()
        .args(["--json", "profiles", "add", "work"])
        .assert()
        .success();
    assert_eq!(json_of(&out)["action"], "added");
    home.lofty()
        .args(["profiles", "add", "home"])
        .assert()
        .success();
    home.lofty()
        .args(["profiles", "add", "home"])
        .assert()
        .code(2);
    home.lofty()
        .args(["profiles", "add", "Bad Name"])
        .assert()
        .code(2);
    assert_eq!(names(), ["home", "work"]);

    let out = home
        .lofty()
        .args(["--json", "profiles", "rename", "work", "job"])
        .assert()
        .success();
    assert_eq!(json_of(&out)["from"], "work");
    assert_eq!(names(), ["home", "job"]);
    let out = home
        .lofty()
        .args(["--json", "profiles", "leftovers"])
        .assert()
        .success();
    assert_eq!(json_of(&out)["leftovers"], serde_json::json!([]));

    // Removing asks; with nobody to ask it is exit 6 and changes nothing.
    home.lofty()
        .args(["--json", "profiles", "remove", "job"])
        .assert()
        .code(6);
    assert_eq!(names(), ["home", "job"]);
    home.lofty()
        .args(["profiles", "remove", "job", "--force"])
        .assert()
        .success();
    assert_eq!(names(), ["home"]);
}

#[test]
fn a_profiles_username_is_its_own_setting() {
    let home = Home::with_profiles("username");
    home.lofty()
        .args([
            "--profile",
            "work",
            "config",
            "set",
            "username",
            "work-user",
        ])
        .assert()
        .success();
    let out = home
        .lofty()
        .args(["--json", "config", "show"])
        .assert()
        .success();
    let v = json_of(&out);
    assert_eq!(v["profiles"]["work"]["username"], "work-user");
    assert!(v.get("username").is_none());
    assert!(v["profiles"]["home"].get("username").is_none());
}

#[test]
fn help_lists_the_standard_surface() {
    lofty()
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("auth"))
        .stdout(predicate::str::contains("properties"))
        .stdout(predicate::str::contains("orders"))
        .stdout(predicate::str::contains("rewards"))
        .stdout(predicate::str::contains("amm"))
        .stdout(predicate::str::contains("self-update"))
        .stdout(predicate::str::contains("mcp"))
        .stdout(predicate::str::contains("completions"));
}

#[test]
fn usage_error_exits_2_with_json_error_dto() {
    let out = lofty()
        .args(["--json", "config", "set", "bogus_key", "x"])
        .assert()
        .code(2);
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("stdout is a JSON error DTO");
    assert_eq!(v["error"]["code"], "usage");
    assert!(v["error"]["message"]
        .as_str()
        .unwrap()
        .contains("unknown config key"));
}

#[test]
fn info_emits_cli_info_v1() {
    let out = lofty().arg("info").assert().success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["schema"], "cli-info/v1");
    assert_eq!(v["name"], "lofty");
    assert_eq!(v["spec"], "piekstra-cli/1");
    let caps: Vec<&str> = v["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap())
        .collect();
    for cap in ["properties", "orders", "account", "rewards", "amm", "api"] {
        assert!(caps.contains(&cap), "missing capability {cap}");
    }
}

#[test]
fn catalog_json_lists_the_internal_surface() {
    let out = lofty()
        .args(["--json", "catalog", "--group", "lp-rewards"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["schema"], "catalog/v1");
    let eps = v["endpoints"].as_array().unwrap();
    assert_eq!(eps.len(), 3);
    assert!(eps
        .iter()
        .all(|e| e["path"].as_str().unwrap().starts_with("/lp-rewards/")));
}

#[test]
fn order_create_validates_before_any_network_or_confirmation() {
    // Bad direction is a usage error (exit 2) regardless of auth state.
    lofty()
        .args([
            "orders",
            "create",
            "--property-id",
            "X",
            "--direction",
            "hold",
            "--price",
            "1.0",
            "--quantity",
            "1",
        ])
        .assert()
        .code(2);
    // Sub-cent price rejected.
    lofty()
        .args([
            "orders",
            "create",
            "--property-id",
            "X",
            "--direction",
            "buy",
            "--price",
            "0.001",
            "--quantity",
            "1",
        ])
        .assert()
        .code(2);
}

#[test]
fn mutations_refuse_to_run_unconfirmed_when_non_interactive() {
    // Confirmation is checked before auth/network, so a valid-but-unconfirmed
    // mutation in non-interactive mode is deterministically exit 6 — it never
    // reaches the keychain or the API, and no order is placed.
    let home = Home::with_profiles("unconfirmed");
    let out = home
        .lofty()
        .args([
            "--json",
            "--profile",
            "work",
            "orders",
            "create",
            "--property-id",
            "X",
            "--direction",
            "buy",
            "--price",
            "1.00",
            "--quantity",
            "1",
        ])
        .assert()
        .code(6);
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["error"]["code"], "confirmation_required");
}

#[test]
fn amm_swap_requires_slippage_bounds() {
    let home = Home::with_profiles("slippage");
    home.lofty()
        .args([
            "--profile",
            "work",
            "amm",
            "swap",
            "--pool-id",
            "1",
            "--side",
            "buy",
            "--tokens",
            "1",
        ])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("--max-usdc"));
    home.lofty()
        .args([
            "--profile",
            "work",
            "amm",
            "swap",
            "--pool-id",
            "1",
            "--side",
            "sell",
            "--tokens",
            "1",
        ])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("--min-usdc"));
}

#[test]
fn amm_quote_wants_exactly_one_amount() {
    lofty()
        .args(["amm", "quote", "--pool-id", "1", "--side", "buy"])
        .assert()
        .code(2);
    lofty()
        .args([
            "amm",
            "quote",
            "--pool-id",
            "1",
            "--side",
            "buy",
            "--tokens",
            "1",
            "--usdc",
            "50",
        ])
        .assert()
        .code(2);
}

#[test]
fn completions_render_for_zsh() {
    lofty()
        .args(["completions", "zsh"])
        .assert()
        .success()
        .stdout(predicate::str::contains("#compdef lofty"));
}

#[test]
fn no_color_in_the_environment_never_fails_a_command() {
    // Any non-empty NO_COLOR disables color (no-color.org); parsed as a
    // bool, the conventional NO_COLOR=1 was a usage error.
    for v in ["1", "true", "0", ""] {
        lofty()
            .env("NO_COLOR", v)
            .args(["completions", "bash"])
            .assert()
            .success();
    }
}

#[test]
fn quote_recenter_bad_args_fail_before_the_keychain_is_touched() {
    // AGENTS.md: validate args and confirm BEFORE touching the keychain or
    // network, so bad args never prompt or hang. A recenter naming neither side
    // must be a usage error (exit 2) — not an auth error, and not a keychain
    // prompt on a machine with no key stored.
    for args in [
        vec![
            "--json",
            "quote",
            "recenter",
            "--property-id",
            "01SAMPLEPROP00000000000001",
        ],
        vec![
            "--json",
            "quote",
            "recenter",
            "--property-id",
            "01SAMPLEPROP00000000000001",
            "--bid",
            "0",
        ],
    ] {
        let out = lofty().args(&args).assert().code(2);
        let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
        let v: serde_json::Value =
            serde_json::from_str(&stdout).expect("stdout is a JSON error DTO");
        assert_eq!(v["error"]["code"], "usage", "args {args:?} → {stdout}");
    }
}

#[test]
fn help_lists_the_quote_primitives() {
    lofty()
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("quote"));
    lofty()
        .args(["quote", "recenter", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--execute"))
        .stdout(predicate::str::contains("--min-ask"))
        .stdout(predicate::str::contains("--allow-out-of-band"));
}

#[test]
fn orders_competitiveness_help_renders() {
    lofty()
        .args(["orders", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("competitiveness"));
    lofty()
        .args(["orders", "comp", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--property-id"));
}

#[test]
fn account_portfolio_help_renders() {
    lofty()
        .args(["account", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("portfolio"));
    lofty()
        .args(["account", "portfolio", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("rent"));
}

#[test]
fn api_refuses_a_plain_http_url_before_the_keychain() {
    let home = Home::with_profiles("plain-http");
    home.lofty()
        .args([
            "--profile",
            "work",
            "api",
            "GET",
            "http://api.example.invalid/v1/account",
        ])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("only https is allowed"));
}

#[test]
fn config_set_refuses_a_base_url_off_https() {
    lofty()
        .args(["config", "set", "base_url", "http://api.example.invalid"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("only https is allowed"));
}
