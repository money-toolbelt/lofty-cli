//! Profiles (cli-common DESIGN.md §2.5): one Lofty account each, named by the owner.
//!
//! Every command that touches an account takes the global `--profile <NAME>`; there is no
//! default. A profile's API key is the vault entry `<profile>/api-key`, except for the
//! profile that adopted the key this CLI kept before it had profiles (`profiles adopt`),
//! which keeps reading that keychain item (`piekstra.lofty`, account `api-key`) where it has
//! always been, so its Always Allow grant carries over.

use std::path::{Path, PathBuf};

use pk_cli_auth::profile::Slot;
use pk_cli_auth::refresh_lock::RefreshLock;
use pk_cli_auth::vault::{keychain_for, KeyStore, ProfileMove, Vault};
use pk_cli_config::profile::command::ProfileHost;
use pk_cli_config::profile::{ProfileName, Profiles};
use pk_cli_config::ConfigStore;
use pk_cli_core::CliError;
use pk_cli_secrets::{QuietRead, Secret};
use serde::{Deserialize, Serialize};

use crate::config::{Config, KEYCHAIN_ACCOUNT};
use crate::BIN;

/// A profile's vault entry is `<profile>/<ENTRY>`.
pub const ENTRY: &str = "api-key";

/// What this CLI keeps per profile, besides its key.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProfileSettings {
    /// Account email (identity label only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
}

/// Where a profile's API key lives.
pub fn slot(cfg: &Config, name: &ProfileName) -> Slot {
    Slot::of(&cfg.profiles, name, ENTRY)
}

/// The profile's username: its own setting, else, for the profile that adopted the
/// earlier sign-in, the top-level `username` that sign-in used.
pub fn username(cfg: &Config, name: &ProfileName) -> Result<Option<String>, CliError> {
    let own: ProfileSettings = cfg.profiles.settings(name)?;
    Ok(own.username.or_else(|| {
        if cfg.profiles.legacy_owner() == Some(name) {
            cfg.username.clone()
        } else {
            None
        }
    }))
}

/// The copy of the config taken before this version first changes it, so an older
/// `lofty` can be put back (CHANGELOG, "Rolling back").
pub const BACKUP_NAME: &str = "config.json.pre-profiles";

fn config_dir(store: &ConfigStore) -> Result<PathBuf, CliError> {
    let path = store.path()?;
    Ok(path.parent().map(Path::to_path_buf).unwrap_or_default())
}

/// Copy the config to [`BACKUP_NAME`] once, before the first write by a `lofty` that has
/// profiles: only while the file holds no `profiles` yet and no backup exists. Owner-only,
/// like the config. Called before every config write.
pub fn backup_once(store: &ConfigStore) -> Result<(), CliError> {
    let path = store.path()?;
    let backup = path.with_file_name(BACKUP_NAME);
    if backup.exists() {
        return Ok(());
    }
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(CliError::Other(format!(
                "reading {} to back it up: {e}",
                path.display()
            )))
        }
    };
    let has_profiles = serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .is_some_and(|v| v.get("profiles").is_some());
    if has_profiles {
        return Ok(());
    }
    let mut open = std::fs::OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
    let written = open.open(&backup).and_then(|mut f| {
        use std::io::Write;
        f.write_all(text.as_bytes())?;
        f.sync_all()
    });
    match written {
        Ok(()) => Ok(()),
        // Another run made it first: theirs is the same file.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(CliError::Other(format!(
            "backing up {} to {}: {e}",
            path.display(),
            backup.display()
        ))),
    }
}

/// [`backup_once`], then save.
pub fn save(store: &ConfigStore, cfg: &Config) -> Result<(), CliError> {
    backup_once(store)?;
    store.save(cfg)
}

/// The lock that a key write and `auth logout --forget` hold, so a forget sees every key
/// written before it decides what is still in use: `profiles.lock` beside the config.
pub fn lock(store: &ConfigStore) -> Result<RefreshLock, CliError> {
    let dir = config_dir(store)?;
    let mut create = std::fs::DirBuilder::new();
    create.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut create, 0o700);
    create
        .create(&dir)
        .map_err(|e| CliError::Other(format!("creating {}: {e}", dir.display())))?;
    Ok(RefreshLock::at(dir.join("profiles.lock")))
}

/// What `auth logout --forget` did.
#[derive(Debug, PartialEq, Eq)]
pub struct Forgotten {
    /// The profile's key was there and is gone.
    pub key_removed: bool,
    /// The connector's bearer token was removed: no other key is left for it to serve.
    pub token_removed: bool,
    /// Why the token was kept: the profiles that still hold a key, and `api-key` when the
    /// pre-profiles key is there and no profile has adopted it yet.
    pub kept_for: Vec<String>,
}

/// `auth logout --forget` for `profile`: its key, its settings (and for the adopted profile
/// the top-level username), and the connector's token only when no other key remains,
/// counting a pre-profiles key no profile has adopted yet as one that does. The check and
/// the removals run under [`lock`], with the config read again inside it, so a key or a
/// profile added meanwhile is seen. The profile's name stays.
pub fn forget(
    store: &ConfigStore,
    keys: &Keys,
    profile: &ProfileName,
) -> Result<Forgotten, CliError> {
    lock(store)?.hold(|| {
        let mut cfg: Config = store.load()?;
        let profile = pk_cli_config::profile::require(Some(profile.as_str()), &cfg.profiles, BIN)?;
        let key_removed = keys.delete(&slot(&cfg, &profile))?;
        let mut kept_for = Vec::new();
        for name in cfg.profiles.names() {
            if *name != profile && keys.holds(&slot(&cfg, name))? {
                kept_for.push(name.to_string());
            }
        }
        if cfg.profiles.legacy_owner().is_none()
            && keys.holds(&Slot::Keychain(KEYCHAIN_ACCOUNT.into()))?
        {
            kept_for.push(KEYCHAIN_ACCOUNT.to_string());
        }
        let token_removed = if kept_for.is_empty() {
            keys.delete_item(pk_cli_mcp::HTTP_TOKEN_ACCOUNT)?
        } else {
            false
        };
        cfg.profiles
            .set_settings(&profile, &ProfileSettings::default())?;
        if cfg.profiles.legacy_owner() == Some(&profile) {
            cfg.username = None;
        }
        save(store, &cfg)?;
        Ok(Forgotten {
            key_removed,
            token_removed,
            kept_for,
        })
    })
}

/// The keychain (the pre-profiles item, and the vault's key) and the vault.
pub struct Keys {
    keychain: Box<dyn KeyStore>,
    vault: Vault,
}

impl Keys {
    /// This CLI's: `piekstra.lofty` (or `$LOFTY_KEYCHAIN_SERVICE`), and
    /// `~/.config/lofty/vault/`. Nothing is read until a key is asked for.
    pub fn for_binary() -> Result<Self, CliError> {
        Ok(Self {
            keychain: Box::new(keychain_for(BIN)),
            vault: Vault::for_binary(BIN)?,
        })
    }

    #[cfg(test)]
    pub fn new(keychain: impl KeyStore + 'static, vault: Vault) -> Self {
        Self {
            keychain: Box::new(keychain),
            vault,
        }
    }

    pub fn get(&self, slot: &Slot) -> Result<Option<Secret>, CliError> {
        match slot {
            Slot::Keychain(account) => self.keychain.get(account),
            Slot::Vault(entry) => self.vault.get(entry),
        }
    }

    pub fn set(&self, slot: &Slot, value: &Secret) -> Result<(), CliError> {
        match slot {
            Slot::Keychain(account) => self.keychain.set(account, value),
            Slot::Vault(entry) => self.vault.put(entry, value),
        }
    }

    /// Whether a key is there, without reading it where that can be avoided: a vault
    /// entry by its file, a keychain item quietly (an item that needs a person to read
    /// is there all the same). Only a store that cannot answer quietly is read.
    pub fn holds(&self, slot: &Slot) -> Result<bool, CliError> {
        match slot {
            Slot::Keychain(account) => Ok(match self.keychain.get_quiet(account)? {
                QuietRead::Found(_) | QuietRead::NeedsPerson => true,
                QuietRead::Absent | QuietRead::AbsentLocked => false,
                _ => self.keychain.get(account)?.is_some(),
            }),
            Slot::Vault(entry) => self.vault.contains(entry),
        }
    }

    /// `true` when a key was there.
    pub fn delete(&self, slot: &Slot) -> Result<bool, CliError> {
        match slot {
            Slot::Keychain(account) => self.keychain.delete(account),
            Slot::Vault(entry) => self.vault.delete(entry),
        }
    }

    /// Remove a keychain item outside any profile (the MCP connector's token).
    pub fn delete_item(&self, account: &str) -> Result<bool, CliError> {
        self.keychain.delete(account)
    }
}

/// The `profiles` command's view of this CLI.
pub struct Host<'a> {
    pub store: &'a ConfigStore,
    pub keys: &'a Keys,
    pub quiet: bool,
}

impl Host<'_> {
    /// Say what a vault move could not attribute, since it left those files alone.
    fn note(&self, moved: ProfileMove) {
        if moved.unreadable > 0 && !self.quiet {
            eprintln!(
                "note: {} file(s) in the vault do not decrypt and were left as they are; \
                 `{BIN} --profile <NAME> auth logout --forget` removes a profile's key, and \
                 deleting ~/.config/{BIN}/vault removes them all",
                moved.unreadable
            );
        }
    }
}

impl ProfileHost for Host<'_> {
    fn bin(&self) -> &str {
        BIN
    }

    fn load(&self) -> Result<Profiles, CliError> {
        Ok(self.store.load::<Config>()?.profiles)
    }

    fn save(&self, profiles: &Profiles) -> Result<(), CliError> {
        let mut cfg: Config = self.store.load()?;
        cfg.profiles = profiles.clone();
        save(self.store, &cfg)
    }

    /// Re-runnable: the command has already checked that `to` is free in the config, and
    /// `Vault::rename_profile` checks the vault before it writes, finishes an entry already
    /// copied by only deleting its source, and finds nothing to do once all have moved.
    fn rename_data(&self, from: &ProfileName, to: &ProfileName) -> Result<(), CliError> {
        // This CLI keeps no browser profile. An adopted key stays where it is: the
        // profile points at it, whatever its name.
        let cfg: Config = self.store.load()?;
        if cfg.profiles.legacy_credential(from).is_some() {
            return Ok(());
        }
        let moved = self.keys.vault.rename_profile(from.as_str(), to.as_str())?;
        self.note(moved);
        Ok(())
    }

    /// Re-runnable: each step treats what is already gone as done, and the profile stays
    /// in the config until all of them have run, so `profiles remove` run again after a
    /// failure finishes. Vault entries first, then the adopted keychain item, then the
    /// top-level username that item's sign-in used.
    fn remove_data(&self, name: &ProfileName, legacy: Option<&str>) -> Result<(), CliError> {
        let moved = self.keys.vault.remove_profile(name.as_str())?;
        self.note(moved);
        if let Some(account) = legacy {
            self.keys.keychain.delete(account)?;
            let mut cfg: Config = self.store.load()?;
            if cfg.username.take().is_some() {
                save(self.store, &cfg)?;
            }
        }
        Ok(())
    }

    fn legacy_credential(&self) -> Result<Option<String>, CliError> {
        // Before profiles the key was the keychain item `api-key` in `piekstra.lofty`.
        // Look without a dialog: an item that needs a person to read is there all the
        // same. Only a store that cannot answer quietly is read, which may ask once.
        let present = self.keys.holds(&Slot::Keychain(KEYCHAIN_ACCOUNT.into()))?;
        Ok(present.then(|| KEYCHAIN_ACCOUNT.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pk_cli_auth::vault::MemoryKeys;
    use pk_cli_config::profile::command::{run, ProfilesCommand};
    use pk_cli_core::CommonArgs;
    use std::sync::Arc;

    /// A temp directory of the test's own, removed when it ends.
    struct Scratch(std::path::PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "lofty-profile-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn name(n: &str) -> ProfileName {
        ProfileName::parse(n).unwrap()
    }

    fn json() -> CommonArgs {
        CommonArgs {
            json: true,
            quiet: true,
            ..CommonArgs::default()
        }
    }

    fn key(c: char) -> Secret {
        Secret::new(format!("lofty_test_{}", c.to_string().repeat(32)))
    }

    struct World {
        tmp: Scratch,
        store: ConfigStore,
        /// The pre-profiles item and the connector token.
        keychain: Arc<MemoryKeys>,
        /// The vault's key, kept apart so a test can cut off one store and not the other.
        vault_keys: Arc<MemoryKeys>,
        keys: Keys,
    }

    fn world(tag: &str) -> World {
        let tmp = Scratch::new(tag);
        let store = ConfigStore::new(BIN).with_override(Some(tmp.0.join("config.json")));
        let keychain = Arc::new(MemoryKeys::new());
        let vault_keys = Arc::new(MemoryKeys::new());
        let vault = Vault::new(Arc::clone(&vault_keys), tmp.0.join("vault"));
        let keys = Keys::new(Arc::clone(&keychain), vault);
        World {
            tmp,
            store,
            keychain,
            vault_keys,
            keys,
        }
    }

    impl World {
        fn run(&self, cmd: ProfilesCommand) -> Result<(), CliError> {
            let host = Host {
                store: &self.store,
                keys: &self.keys,
                quiet: true,
            };
            run(&cmd, &host, &json())
        }
        fn cfg(&self) -> Config {
            self.store.load().unwrap()
        }
        fn names(&self) -> Vec<String> {
            self.cfg().profiles.names().map(|n| n.to_string()).collect()
        }
    }

    #[test]
    fn adopt_names_the_pre_profiles_key_where_it_is() {
        let w = world("adopt");
        // A sign-in from before profiles: the item, and the top-level username.
        w.keychain.set(KEYCHAIN_ACCOUNT, &key('a')).unwrap();
        w.store
            .save(&Config {
                username: Some("owner@example.com".into()),
                ..Config::default()
            })
            .unwrap();

        w.run(ProfilesCommand::Adopt {
            name: "home".into(),
        })
        .unwrap();
        let cfg = w.cfg();
        assert_eq!(w.names(), ["home"]);
        assert_eq!(
            slot(&cfg, &name("home")),
            Slot::Keychain(KEYCHAIN_ACCOUNT.into())
        );
        assert_eq!(
            w.keys
                .get(&slot(&cfg, &name("home")))
                .unwrap()
                .unwrap()
                .expose(),
            key('a').expose()
        );
        assert_eq!(
            username(&cfg, &name("home")).unwrap().as_deref(),
            Some("owner@example.com")
        );
        // The item was not moved, and adopting again changes nothing.
        w.run(ProfilesCommand::Adopt {
            name: "home".into(),
        })
        .unwrap();
        assert!(w.keychain.get(KEYCHAIN_ACCOUNT).unwrap().is_some());
        // A second name cannot take it.
        assert!(w
            .run(ProfilesCommand::Adopt {
                name: "work".into()
            })
            .is_err());
    }

    #[test]
    fn adopt_with_no_earlier_key_is_a_usage_error() {
        let w = world("adopt-none");
        let err = w
            .run(ProfilesCommand::Adopt {
                name: "home".into(),
            })
            .unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert!(w.names().is_empty());
    }

    #[test]
    fn add_list_rename_remove_move_the_vault_entry() {
        let w = world("crud");
        w.run(ProfilesCommand::Add {
            name: "work".into(),
        })
        .unwrap();
        w.run(ProfilesCommand::List).unwrap();
        assert_eq!(w.names(), ["work"]);
        let cfg = w.cfg();
        let work = slot(&cfg, &name("work"));
        assert_eq!(work, Slot::Vault("work/api-key".into()));
        w.keys.set(&work, &key('w')).unwrap();

        w.run(ProfilesCommand::Rename {
            from: "work".into(),
            to: "job".into(),
        })
        .unwrap();
        assert_eq!(w.names(), ["job"]);
        let cfg = w.cfg();
        assert!(w.keys.get(&work).unwrap().is_none());
        assert_eq!(
            w.keys
                .get(&slot(&cfg, &name("job")))
                .unwrap()
                .unwrap()
                .expose(),
            key('w').expose()
        );

        w.run(ProfilesCommand::Remove {
            name: "job".into(),
            force: true,
        })
        .unwrap();
        assert!(w.names().is_empty());
        assert!(w
            .keys
            .get(&Slot::Vault("job/api-key".into()))
            .unwrap()
            .is_none());
    }

    #[test]
    fn an_adopted_profile_renames_without_moving_and_removes_its_item() {
        let w = world("adopted-crud");
        w.keychain.set(KEYCHAIN_ACCOUNT, &key('a')).unwrap();
        w.store
            .save(&Config {
                username: Some("owner@example.com".into()),
                ..Config::default()
            })
            .unwrap();
        w.run(ProfilesCommand::Adopt {
            name: "home".into(),
        })
        .unwrap();
        let writes = w.keychain.writes();

        w.run(ProfilesCommand::Rename {
            from: "home".into(),
            to: "main".into(),
        })
        .unwrap();
        assert_eq!(
            w.keychain.writes(),
            writes,
            "nothing written to the keychain"
        );
        let cfg = w.cfg();
        assert_eq!(
            slot(&cfg, &name("main")),
            Slot::Keychain(KEYCHAIN_ACCOUNT.into())
        );
        assert!(w.keychain.get(KEYCHAIN_ACCOUNT).unwrap().is_some());

        w.run(ProfilesCommand::Remove {
            name: "main".into(),
            force: true,
        })
        .unwrap();
        assert!(w.keychain.get(KEYCHAIN_ACCOUNT).unwrap().is_none());
        let cfg = w.cfg();
        assert!(cfg.profiles.is_empty());
        assert!(cfg.username.is_none());
    }

    /// A sign-in from before profiles: the item, and the top-level username.
    fn pre_profiles(w: &World) {
        w.keychain.set(KEYCHAIN_ACCOUNT, &key('a')).unwrap();
        w.store
            .save(&Config {
                username: Some("owner@example.com".into()),
                ..Config::default()
            })
            .unwrap();
    }

    fn add_signed_in(w: &World, name: &str, c: char) {
        w.run(ProfilesCommand::Add { name: name.into() }).unwrap();
        let cfg = w.cfg();
        w.keys
            .set(&slot(&cfg, &super::tests::name(name)), &key(c))
            .unwrap();
    }

    fn token() -> Secret {
        Secret::new("t".repeat(64))
    }

    /// Review item 1: a forget never takes the pre-profiles key with it while no profile
    /// has adopted it, and keeps the connector token for it.
    #[test]
    fn forget_keeps_an_unadopted_pre_profiles_key_and_the_token() {
        let w = world("forget-unadopted");
        pre_profiles(&w);
        w.keychain
            .set(pk_cli_mcp::HTTP_TOKEN_ACCOUNT, &token())
            .unwrap();
        add_signed_in(&w, "work", 'w');

        let done = forget(&w.store, &w.keys, &name("work")).unwrap();
        assert_eq!(
            done,
            Forgotten {
                key_removed: true,
                token_removed: false,
                kept_for: vec![KEYCHAIN_ACCOUNT.to_string()],
            }
        );
        assert!(w.keychain.get(KEYCHAIN_ACCOUNT).unwrap().is_some());
        assert!(w
            .keychain
            .get(pk_cli_mcp::HTTP_TOKEN_ACCOUNT)
            .unwrap()
            .is_some());
        assert!(w
            .keys
            .get(&Slot::Vault("work/api-key".into()))
            .unwrap()
            .is_none());
        // The name stays, and the top-level username is not this profile's to clear.
        assert_eq!(w.names(), ["work"]);
        assert_eq!(w.cfg().username.as_deref(), Some("owner@example.com"));
    }

    #[test]
    fn forget_keeps_the_token_while_another_profile_holds_a_key_and_removes_it_after() {
        let w = world("forget-token");
        pre_profiles(&w);
        w.run(ProfilesCommand::Adopt {
            name: "home".into(),
        })
        .unwrap();
        add_signed_in(&w, "work", 'w');
        w.keychain
            .set(pk_cli_mcp::HTTP_TOKEN_ACCOUNT, &token())
            .unwrap();

        // The adopted profile: its item and the top-level username go; work keeps the token.
        let done = forget(&w.store, &w.keys, &name("home")).unwrap();
        assert!(done.key_removed && !done.token_removed);
        assert_eq!(done.kept_for, ["work"]);
        assert!(w.keychain.get(KEYCHAIN_ACCOUNT).unwrap().is_none());
        assert!(w.cfg().username.is_none());

        // The last key: the token goes with it.
        let done = forget(&w.store, &w.keys, &name("work")).unwrap();
        assert!(done.key_removed && done.token_removed);
        assert!(done.kept_for.is_empty());
        // Both names stay; forgetting again finds nothing and is not an error.
        assert_eq!(w.names(), ["home", "work"]);
        let again = forget(&w.store, &w.keys, &name("work")).unwrap();
        assert!(!again.key_removed);
    }

    /// Review item 2: the config as an older `lofty` wrote it is kept once, before the
    /// first write, and never overwritten.
    #[test]
    fn the_first_write_keeps_the_pre_profiles_config() {
        let w = world("backup");
        pre_profiles(&w);
        let before = std::fs::read_to_string(w.tmp.0.join("config.json")).unwrap();
        w.run(ProfilesCommand::Adopt {
            name: "home".into(),
        })
        .unwrap();
        let backup = w.tmp.0.join(BACKUP_NAME);
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), before);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&backup).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        w.run(ProfilesCommand::Add {
            name: "work".into(),
        })
        .unwrap();
        forget(&w.store, &w.keys, &name("home")).unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), before);
    }

    #[test]
    fn no_backup_is_made_without_a_config_or_after_profiles() {
        let w = world("no-backup");
        w.run(ProfilesCommand::Add {
            name: "work".into(),
        })
        .unwrap();
        assert!(!w.tmp.0.join(BACKUP_NAME).exists());
        w.run(ProfilesCommand::Add {
            name: "home".into(),
        })
        .unwrap();
        assert!(!w.tmp.0.join(BACKUP_NAME).exists());
    }

    /// Review item 3: a remove that fails after its first step (vault entries gone, the
    /// keychain out of reach) leaves the profile configured, and run again it finishes.
    #[test]
    fn a_remove_cut_short_after_its_first_step_finishes_when_run_again() {
        let w = world("remove-resume");
        pre_profiles(&w);
        w.run(ProfilesCommand::Adopt {
            name: "home".into(),
        })
        .unwrap();
        // An entry under the adopted name too, so the vault step has work to do.
        w.keys
            .set(&Slot::Vault("home/api-key".into()), &key('v'))
            .unwrap();

        w.keychain.cut_off();
        let remove = || {
            w.run(ProfilesCommand::Remove {
                name: "home".into(),
                force: true,
            })
        };
        assert!(remove().is_err());
        assert!(w
            .keys
            .get(&Slot::Vault("home/api-key".into()))
            .unwrap()
            .is_none());
        assert_eq!(
            w.names(),
            ["home"],
            "still configured, so it can be run again"
        );
        w.keychain.reconnect();
        assert!(w.keychain.get(KEYCHAIN_ACCOUNT).unwrap().is_some());

        remove().unwrap();
        assert!(w.names().is_empty());
        assert!(w.keychain.get(KEYCHAIN_ACCOUNT).unwrap().is_none());
        assert!(w.cfg().username.is_none());
        // And once more: nothing is left, which is a usage error naming no profile.
        assert_eq!(remove().unwrap_err().exit_code(), 2);
    }

    /// Review item 3: a rename whose vault step fails leaves everything under the old
    /// name, and run again it finishes; a taken target name moves nothing.
    #[test]
    fn a_rename_that_fails_resumes_and_a_taken_name_moves_nothing() {
        let w = world("rename-resume");
        add_signed_in(&w, "work", 'w');
        add_signed_in(&w, "home", 'h');
        let rename = |to: &str| {
            w.run(ProfilesCommand::Rename {
                from: "work".into(),
                to: to.into(),
            })
        };

        assert!(rename("home").is_err());
        assert_eq!(
            w.keys
                .get(&Slot::Vault("home/api-key".into()))
                .unwrap()
                .unwrap()
                .expose(),
            key('h').expose()
        );

        w.vault_keys.cut_off();
        assert!(rename("job").is_err());
        assert_eq!(w.names(), ["home", "work"]);
        w.vault_keys.reconnect();
        assert!(w
            .keys
            .get(&Slot::Vault("work/api-key".into()))
            .unwrap()
            .is_some());

        rename("job").unwrap();
        assert_eq!(w.names(), ["home", "job"]);
        assert_eq!(
            w.keys
                .get(&Slot::Vault("job/api-key".into()))
                .unwrap()
                .unwrap()
                .expose(),
            key('w').expose()
        );
        assert!(w
            .keys
            .get(&Slot::Vault("work/api-key".into()))
            .unwrap()
            .is_none());
    }

    #[test]
    fn a_new_profiles_username_is_its_own() {
        let mut cfg = Config {
            username: Some("owner@example.com".into()),
            ..Config::default()
        };
        cfg.profiles.add(name("work"));
        assert_eq!(username(&cfg, &name("work")).unwrap(), None);
        cfg.profiles
            .set_settings(
                &name("work"),
                &ProfileSettings {
                    username: Some("work@example.com".into()),
                },
            )
            .unwrap();
        assert_eq!(
            username(&cfg, &name("work")).unwrap().as_deref(),
            Some("work@example.com")
        );
    }
}
