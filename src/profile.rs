//! Profiles (cli-common DESIGN.md §2.5): one Lofty account each, named by the owner.
//!
//! Every command that touches an account takes the global `--profile <NAME>`; there is no
//! default. A profile's API key is the vault entry `<profile>/api-key`, except for the
//! profile that adopted the key this CLI kept before it had profiles (`profiles adopt`),
//! which keeps reading that keychain item (`piekstra.lofty`, account `api-key`) where it has
//! always been, so its Always Allow grant carries over.

use pk_cli_auth::profile::Slot;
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
        self.store.save(&cfg)
    }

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

    fn remove_data(&self, name: &ProfileName, legacy: Option<&str>) -> Result<(), CliError> {
        if let Some(account) = legacy {
            self.keys.keychain.delete(account)?;
        }
        let moved = self.keys.vault.remove_profile(name.as_str())?;
        self.note(moved);
        // The adopted profile's username was the top-level one.
        if legacy.is_some() {
            let mut cfg: Config = self.store.load()?;
            if cfg.username.take().is_some() {
                self.store.save(&cfg)?;
            }
        }
        Ok(())
    }

    fn legacy_credential(&self) -> Result<Option<String>, CliError> {
        // Before profiles the key was the keychain item `api-key` in `piekstra.lofty`.
        // Look without a dialog: an item that needs a person to read is there all the
        // same. Only a store that cannot answer quietly is read, which may ask once.
        let present = match self.keys.keychain.get_quiet(KEYCHAIN_ACCOUNT)? {
            QuietRead::Found(_) | QuietRead::NeedsPerson => true,
            QuietRead::Absent | QuietRead::AbsentLocked => false,
            _ => self.keys.keychain.get(KEYCHAIN_ACCOUNT)?.is_some(),
        };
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
        _tmp: Scratch,
        store: ConfigStore,
        keychain: Arc<MemoryKeys>,
        keys: Keys,
    }

    fn world(tag: &str) -> World {
        let tmp = Scratch::new(tag);
        let store = ConfigStore::new(BIN).with_override(Some(tmp.0.join("config.json")));
        let keychain = Arc::new(MemoryKeys::new());
        let vault = Vault::new(Arc::clone(&keychain), tmp.0.join("vault"));
        let keys = Keys::new(Arc::clone(&keychain), vault);
        World {
            _tmp: tmp,
            store,
            keychain,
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
