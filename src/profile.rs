//! Profiles (cli-common DESIGN.md §2.5): one Lofty account each, named by the owner.
//!
//! Every command that touches an account takes the global `--profile <NAME>`; there is no
//! default. A profile's API key is the vault entry `<storage name>/api-key`, the storage name
//! drawn when the profile is added and the same through a rename, except for the profile that adopted the key this CLI kept before it had profiles (`profiles adopt`),
//! which keeps reading that keychain item (`piekstra.lofty`, account `api-key`) where it has
//! always been, so its Always Allow grant carries over.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pk_cli_auth::profile::{remove_vault_leftover, store_signin, vault_leftovers, Slot};
use pk_cli_auth::refresh_lock::RefreshLock;
use pk_cli_auth::vault::{keychain_for, KeyStore, Vault, KEY_UNUSABLE, KEY_WAIT};
use pk_cli_config::profile::command::{
    self, update_in, Change, DropEntry, ProfileHost, ProfilesCommand,
};
use pk_cli_config::profile::leftovers::{Leftover, Leftovers, LeftoversArgs};
use pk_cli_config::profile::{DefaultHelp, ProfileName, Profiles, StoredProfile};
use pk_cli_config::ConfigStore;
use pk_cli_core::private_file::{self, Replace};
use pk_cli_core::{CliError, CommonArgs, Reason};
use pk_cli_secrets::{QuietRead, Secret};
use serde::{Deserialize, Serialize};

use crate::config::{Config, KEYCHAIN_ACCOUNT};
use crate::BIN;

/// A profile's vault entry is `<storage name>/<ENTRY>`.
pub const ENTRY: &str = "api-key";

/// What this CLI keeps per profile, besides its key.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProfileSettings {
    /// Account email (identity label only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
}

/// Where a profile's API key lives.
pub fn slot(profile: &StoredProfile) -> Slot {
    Slot::for_profile(profile, ENTRY)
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

/// The copy of the config as the last `lofty` from before profiles left it, so that one can
/// be put back (CHANGELOG, "Rolling back").
pub const BACKUP_NAME: &str = "config.json.pre-profiles";

fn config_dir(store: &ConfigStore) -> Result<PathBuf, CliError> {
    let path = store.path()?;
    Ok(path.parent().map(Path::to_path_buf).unwrap_or_default())
}

/// The config file's text when a `lofty` from before profiles wrote it: this version always
/// writes `profiles`, even empty, and the earlier ones never did.
fn pre_profiles_config(path: &Path) -> Result<Option<String>, CliError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(CliError::Other(format!("reading {}: {e}", path.display()))),
    };
    let has_profiles = serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .is_some_and(|v| v.get("profiles").is_some());
    Ok((!has_profiles).then_some(text))
}

/// Copy a config that a `lofty` from before profiles wrote to [`BACKUP_NAME`], whole or not
/// at all, owner-only, in place of any earlier copy: after a rollback and a second upgrade
/// the older copy is out of date. A file this version wrote is never copied
/// ([`pre_profiles_config`]), so the copy stands until an earlier version writes again.
/// Every config write calls it under the config's lock, just before the new file replaces
/// the old one; a write that then fails copies the same file when it is run again.
fn back_up_pre_profiles(store: &ConfigStore) -> Result<(), CliError> {
    let path = store.path()?;
    let backup = path.with_file_name(BACKUP_NAME);
    let Some(text) = pre_profiles_config(&path)? else {
        return Ok(());
    };
    private_file::write(&backup, text.as_bytes(), Replace::Always).map_err(|e| {
        CliError::Other(format!(
            "backing up {} to {}: {e}",
            path.display(),
            backup.display()
        ))
    })
}

/// Take the earlier sign-in's username, an email address, out of [`BACKUP_NAME`]: called
/// when that sign-in is forgotten or its profile removed. A copy with nothing else in it, or
/// one that does not read, is deleted.
fn scrub_backup(store: &ConfigStore) -> Result<(), CliError> {
    let backup = store.path()?.with_file_name(BACKUP_NAME);
    let failed = |e: std::io::Error| {
        CliError::Other(format!(
            "removing the account's username from {}: {e}",
            backup.display()
        ))
    };
    let text = match std::fs::read(&backup) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(failed(e)),
    };
    let mut rest: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(&text).unwrap_or_default();
    let had_username = rest.remove("username").is_some();
    if rest.is_empty() {
        return std::fs::remove_file(&backup).map_err(failed);
    }
    if had_username {
        let text = serde_json::to_vec_pretty(&rest)
            .map_err(|e| CliError::Other(format!("encoding the config backup: {e}")))?;
        private_file::write(&backup, &text, Replace::Always).map_err(failed)?;
    }
    Ok(())
}

/// The one way this CLI writes its config: [`ConfigStore::update`], the locked
/// read-modify-write, with [`back_up_pre_profiles`] before the write. Keep `change` free of network,
/// keychain and prompts: do those first, and check again in `change` what they relied on.
pub fn update<R>(
    store: &ConfigStore,
    change: impl FnOnce(&mut Config) -> Result<R, CliError>,
) -> Result<R, CliError> {
    store.update(|cfg: &mut Config| {
        let out = change(cfg)?;
        back_up_pre_profiles(store)?;
        Ok(out)
    })
}

/// Set or clear `name`'s username. Clearing it for the profile that adopted the earlier
/// sign-in also clears the top-level one, which it would otherwise still read.
pub fn set_username(
    cfg: &mut Config,
    name: &ProfileName,
    value: Option<String>,
) -> Result<(), CliError> {
    if value.is_none() && cfg.profiles.legacy_owner() == Some(name) {
        cfg.username = None;
    }
    let mut settings: ProfileSettings = cfg.profiles.settings(name)?;
    settings.username = value;
    cfg.profiles.set_settings(name, &settings)
}

/// The lock that a key write and `auth logout --forget` hold, so a forget sees every key
/// written before it decides what is still in use: `profiles.lock` beside the config. It
/// guards the keychain and the vault, not the config, whose own lock ([`update`]) must not
/// be held across a keychain call. Taken before the config's lock, never inside it.
fn lock(store: &ConfigStore) -> Result<RefreshLock, CliError> {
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

/// Another command removed `profile` after this one read it.
fn removed(profile: &StoredProfile, outcome: &str) -> CliError {
    CliError::Other(format!(
        "profile `{}` was removed while this command worked on its key; {outcome}",
        profile.name()
    ))
    .with_remedy(format!(
        "see `{BIN} profiles list`, then run this again for the profile you mean"
    ))
}

/// Store `profile`'s key, where the command found it before it prompted for the key or checked
/// it with Lofty. The config is read again under [`lock`]: if the profile has gone by now,
/// nothing is stored, also when one of its name was added since. A rename is no obstacle.
pub fn store_key(
    store: &ConfigStore,
    keys: &Keys,
    profile: &StoredProfile,
    key: &Secret,
) -> Result<(), CliError> {
    let load = || Ok(store.load::<Config>()?.profiles);
    store_signin(&lock(store)?, load, profile, |_| {
        keys.set(&slot(profile), key)
            .map_err(|e| keys.own_remedy(e, Some(profile.name())))
    })
}

/// In [`Forgotten::kept_for`]: the key from before profiles, which no profile has adopted.
const UNADOPTED: &str = "the key from before profiles (name it with `lofty profiles adopt \
                         <NAME>`, then `lofty --profile <NAME> auth logout --forget`)";

/// In [`Forgotten::kept_for`]: a vault entry no configured profile has.
const UNNAMED: &str = "a vault entry no profile has (`lofty profiles leftovers` lists it)";

/// What `auth logout --forget` did.
#[derive(Debug, PartialEq, Eq)]
pub struct Forgotten {
    /// The profile's key was there and is gone.
    pub key_removed: bool,
    /// The connector's bearer token was removed: no other key is left for it to serve.
    pub token_removed: bool,
    /// Why the token was kept, in words for a person: the profiles that still hold a key,
    /// [`UNADOPTED`] when the pre-profiles key is there and no profile has adopted it yet,
    /// and [`UNNAMED`] when only an entry no profile has is left in the vault.
    pub kept_for: Vec<String>,
}

/// `auth logout --forget` for `profile`: its key, its settings (and for the adopted profile
/// the top-level username), and the connector's token only when no other key remains,
/// counting a pre-profiles key no profile has adopted yet as one that does. The check and
/// the removals run under [`lock`], with the config read again inside it, so a key or a
/// profile added meanwhile is seen. The settings are cleared after that keychain work, in
/// one [`update`] that touches this profile alone. The profile's name stays.
pub fn forget(
    store: &ConfigStore,
    keys: &Keys,
    profile: &StoredProfile,
) -> Result<Forgotten, CliError> {
    lock(store)?.hold(|| {
        let cfg: Config = store.load()?;
        let name = (cfg.profiles.holder(profile)).map_err(|_| removed(profile, "nothing was"))?;
        // Every profile is looked up before anything goes: one that does not read stops it.
        let others = (cfg.profiles.names().filter(|other| **other != name))
            .map(|other| cfg.profiles.stored(other))
            .collect::<Result<Vec<_>, _>>()?;
        let key_removed = keys.delete(&slot(profile))?;
        let mut kept_for = Vec::new();
        for other in &others {
            if keys.holds(&slot(other))? {
                kept_for.push(format!("profile `{}`", other.name()));
            }
        }
        if cfg.profiles.legacy_owner().is_none()
            && keys.holds(&Slot::Keychain(KEYCHAIN_ACCOUNT.into()))?
        {
            kept_for.push(UNADOPTED.to_string());
        }
        // The vault's own key goes with its last entry, whoever that entry belongs to.
        if !keys.vault.clear_if_empty()? && kept_for.is_empty() {
            kept_for.push(UNNAMED.to_string());
        }
        let token_removed = if kept_for.is_empty() {
            keys.delete_item(pk_cli_mcp::HTTP_TOKEN_ACCOUNT)?
        } else {
            false
        };
        update(store, |now| {
            let name = (now.profiles.holder(profile))
                .map_err(|_| removed(profile, "its key is gone with it"))?;
            if now.profiles.legacy_owner() == Some(&name) {
                scrub_backup(store)?;
            }
            set_username(now, &name, None)
        })?;
        Ok(Forgotten {
            key_removed,
            token_removed,
            kept_for,
        })
    })
}

/// The keychain (the pre-profiles item, and the vault's key) and the vault.
pub struct Keys {
    keychain: Arc<dyn KeyStore>,
    vault: Vault,
    /// Set for a server ([`Keys::bounded`]): its reads of the pre-profiles item.
    bound: Option<BoundedRead>,
}

/// Reads of a keychain item that wait at most `wait`, as `Vault::bound_key_reads` holds the
/// vault's: one that a dialog holds up is left to answer in the background, and until it does
/// no other is started. An answer nobody was waiting for is good for `wait` from when it came:
/// a later call reads again, since a sign-in or a logout can have changed the item.
struct BoundedRead {
    wait: Duration,
    pending: Mutex<Option<Receiver<(Instant, Answer)>>>,
}

type Answer = Result<Option<Secret>, CliError>;

impl BoundedRead {
    fn get(&self, keychain: &Arc<dyn KeyStore>, account: &str) -> Answer {
        let mut pending = self.pending.lock().unwrap();
        if let Some(rx) = pending.take() {
            match rx.try_recv() {
                // What a person allowed while nobody was asking serves this call.
                Ok((came, answer)) if came.elapsed() <= self.wait => return answer,
                Ok(_) => {}
                Err(mpsc::TryRecvError::Empty) => {
                    *pending = Some(rx);
                    return Err(waiting_for_keychain());
                }
                Err(mpsc::TryRecvError::Disconnected) => {}
            }
        }
        let (tx, rx) = mpsc::channel();
        let (keychain, account) = (Arc::clone(keychain), account.to_string());
        std::thread::spawn(move || {
            let answer = keychain.get(&account);
            let _ = tx.send((Instant::now(), answer));
        });
        match rx.recv_timeout(self.wait) {
            Ok((_, answer)) => answer,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                *pending = Some(rx);
                Err(waiting_for_keychain())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(CliError::Keychain(
                "the keychain read of the API key ended without an answer".into(),
            )),
        }
    }
}

fn waiting_for_keychain() -> CliError {
    CliError::Auth(
        "the keychain has not yet answered whether this program may read the API key; on macOS \
         a dialog asking for it is open"
            .into(),
    )
    .because(Reason::KeyNotRead)
    .with_remedy(
        "answer the keychain dialog, choosing Always Allow so it does not ask again, then try \
         again",
    )
}

impl Keys {
    /// This CLI's: `piekstra.lofty` (or `$LOFTY_KEYCHAIN_SERVICE`), and
    /// `~/.config/lofty/vault/`. Nothing is read until a key is asked for.
    pub fn for_binary() -> Result<Self, CliError> {
        Ok(Self {
            keychain: Arc::new(keychain_for(BIN)),
            vault: Vault::for_binary(BIN)?,
            bound: None,
        })
    }

    /// For a server, which nobody may be watching: one `Keys` for its whole run, whose vault
    /// reads its key once, and whose keychain reads each wait at most [`KEY_WAIT`].
    pub fn for_server() -> Result<Self, CliError> {
        Ok(Self::for_binary()?.bounded(KEY_WAIT))
    }

    fn bounded(mut self, wait: Duration) -> Self {
        self.vault = self.vault.bound_key_reads(wait);
        self.bound = Some(BoundedRead {
            wait,
            pending: Mutex::new(None),
        });
        self
    }

    /// A read's or a write's error with a remedy in this CLI's own commands, for the key of
    /// `profile` where one is known. A damaged key is replaced alone. Without the vault's key no entry
    /// can be read, and the key item is made again once the entries are gone.
    pub fn own_remedy(&self, e: CliError, profile: Option<&ProfileName>) -> CliError {
        if e.reason() == Some(KEY_UNUSABLE) {
            return e.with_remedy(format!(
                "no key in the vault can be read without it: run `{BIN} --profile <NAME> auth \
                 logout --forget` for each profile but an adopted one, whose key is not in the \
                 vault, then `{BIN} --profile <NAME> auth login`. If it still fails, delete the \
                 .pkv files left in {} and do both again",
                self.vault.dir().display()
            ));
        }
        if e.reason() == Some(Reason::CredentialUnreadable) {
            return e.with_remedy(format!(
                "replace it with `{BIN} --profile {} auth login --overwrite`; the other \
                 profiles' keys are unaffected",
                profile.map_or("<NAME>", ProfileName::as_str)
            ));
        }
        e
    }

    /// `profile`'s key, its errors naming this CLI's commands for that profile.
    pub fn of(&self, profile: &StoredProfile) -> Result<Option<Secret>, CliError> {
        self.get(&slot(profile))
            .map_err(|e| self.own_remedy(e, Some(profile.name())))
    }

    /// Whether a key could be stored in `slot`, before one is asked for. For a vault entry it
    /// reads the vault's key where there is one, which the write would need.
    pub fn before_signin(&self, profile: &StoredProfile) -> Result<(), CliError> {
        match slot(profile) {
            Slot::Vault(_) => self.vault.before_signin(),
            Slot::Keychain(_) => self.keychain.reach().failure().map_or(Ok(()), Err),
        }
        .map_err(|e| self.own_remedy(e, Some(profile.name())))
    }

    #[cfg(test)]
    pub fn new(keychain: impl KeyStore + 'static, vault: Vault) -> Self {
        Self {
            keychain: Arc::new(keychain),
            vault,
            bound: None,
        }
    }

    pub fn get(&self, slot: &Slot) -> Result<Option<Secret>, CliError> {
        match slot {
            Slot::Keychain(account) => match &self.bound {
                Some(bound) => bound.get(&self.keychain, account),
                None => self.keychain.get(account),
            },
            Slot::Vault(entry) => self.vault.get(entry.own()?),
        }
    }

    pub fn set(&self, slot: &Slot, value: &Secret) -> Result<(), CliError> {
        match slot {
            Slot::Keychain(account) => self.keychain.set(account, value),
            Slot::Vault(entry) => self.vault.put(entry.own()?, value),
        }
    }

    /// Whether a key is there, without reading it where that can be avoided: a vault
    /// entry by its file, a keychain item quietly (an item that needs a person to read, or is
    /// damaged, is there all the same). Only a store that cannot answer quietly is read.
    pub fn holds(&self, slot: &Slot) -> Result<bool, CliError> {
        match slot {
            Slot::Keychain(account) => Ok(match self.keychain.get_quiet(account) {
                Ok(QuietRead::Found(_) | QuietRead::NeedsPerson) => true,
                Ok(QuietRead::Absent | QuietRead::AbsentLocked) => false,
                Ok(_) => self.keychain.get(account)?.is_some(),
                Err(e) if e.reason() == Some(Reason::CredentialUnreadable) => true,
                Err(e) => return Err(e),
            }),
            Slot::Vault(entry) => self.vault.contains(entry),
        }
    }

    /// `true` when a key was there.
    pub fn delete(&self, slot: &Slot) -> Result<bool, CliError> {
        match slot {
            Slot::Keychain(account) => self.keychain.delete(account),
            Slot::Vault(entry) if entry.spared() => Ok(false),
            Slot::Vault(entry) => self.vault.delete(entry),
        }
    }

    /// Remove a keychain item outside any profile (the MCP connector's token).
    pub fn delete_item(&self, account: &str) -> Result<bool, CliError> {
        self.keychain.delete(account)
    }
}

/// `lofty profiles …`.
pub fn run(cmd: &ProfilesCommand, host: &Host<'_>, common: &CommonArgs) -> Result<(), CliError> {
    match cmd {
        ProfilesCommand::Add { .. } => {
            // Before the add, which writes `profiles` into the file.
            let earlier = earlier_sign_in_may_remain(host.store)?;
            command::run(cmd, host, common)?;
            if earlier && !common.quiet {
                eprintln!(
                    "note: this config is from before profiles, and no profile has its sign-in \
                     yet. If you were signed in, `{BIN} profiles adopt <NAME>` names that \
                     sign-in, under a name not added already"
                );
            }
            Ok(())
        }
        _ => command::run(cmd, host, common),
    }
}

/// Whether the config shows a sign-in from before profiles that no profile has adopted. It
/// reads the file alone: the key itself is a keychain item, which `profiles adopt` looks for.
fn earlier_sign_in_may_remain(store: &ConfigStore) -> Result<bool, CliError> {
    let cfg: Config = store.load()?;
    Ok(cfg.profiles.legacy_owner().is_none()
        && (cfg.username.is_some() || pre_profiles_config(&store.path()?)?.is_some()))
}

/// The `profiles` command's view of this CLI.
pub struct Host<'a> {
    pub store: &'a ConfigStore,
    pub keys: &'a Keys,
}

impl ProfileHost for Host<'_> {
    type Help = DefaultHelp;

    fn bin(&self) -> &str {
        BIN
    }

    fn load(&self) -> Result<Profiles, CliError> {
        Ok(self.store.load::<Config>()?.profiles)
    }

    fn save(&self, profiles: &Profiles) -> Result<(), CliError> {
        update(self.store, |cfg| {
            cfg.profiles = profiles.clone();
            Ok(())
        })
    }

    fn update(&self, change: Change<'_>) -> Result<(), CliError> {
        update_in(
            self.store,
            |cfg: &mut Config| &mut cfg.profiles,
            &mut |profiles| {
                change(profiles)?;
                back_up_pre_profiles(self.store)
            },
        )
    }

    /// Re-runnable: each step treats what is already gone as done, and the profile stays in the
    /// config until all of them have run. The vault entry goes by name, which needs no vault
    /// key: a lost one must not keep a profile from being removed. Then the adopted keychain
    /// item and the top-level username that item's sign-in used, here and in the config's
    /// backup. It all runs under [`lock`], the config entry last, so a sign-in that waited for
    /// that finds no such profile ([`store_key`]).
    fn remove_data(&self, gone: &StoredProfile, drop_entry: DropEntry<'_>) -> Result<(), CliError> {
        let delete = || {
            self.keys.vault.remove_entries(gone.storage(), &[ENTRY])?;
            let Some(account) = gone.legacy_credential() else {
                return Ok(());
            };
            self.keys.keychain.delete(account)?;
            update(self.store, |cfg| {
                // Unless another profile has adopted a sign-in since: it is that one's now.
                let owner = cfg.profiles.legacy_owner();
                if owner.is_none() || owner == cfg.profiles.holder(gone).ok().as_ref() {
                    cfg.username = None;
                    scrub_backup(self.store)?;
                }
                Ok(())
            })
        };
        lock(self.store)?.forget_then(delete, drop_entry)
    }

    /// The vault's entries: this CLI keeps no browser profile and no file for a profile.
    fn leftovers(&self, args: &LeftoversArgs, found: &mut Leftovers) -> Result<(), CliError> {
        vault_leftovers(&self.keys.vault, args, &[], found)
    }

    fn remove_leftover(&self, left: &Leftover) -> Result<(), CliError> {
        lock(self.store)?.forget(|| {
            remove_vault_leftover(&self.keys.vault, left)?;
            self.keys.vault.clear_if_empty().map(drop)
        })
    }

    fn leftovers_failure(&self, e: CliError) -> CliError {
        self.keys.own_remedy(e, None)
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
        // The lock too goes in the test's directory, never the real `~/.config/lofty`.
        let store = ConfigStore::new(BIN)
            .with_override(Some(tmp.0.join("config.json")))
            .with_lock_dir(&tmp.0);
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
            };
            run(&cmd, &host, &json())
        }
        fn cfg(&self) -> Config {
            self.store.load().unwrap()
        }
        fn stored(&self, profile: &str) -> StoredProfile {
            self.cfg().profiles.stored(&name(profile)).unwrap()
        }
        fn slot(&self, profile: &str) -> Slot {
            slot(&self.stored(profile))
        }
        fn remove(&self, name: &str) -> Result<(), CliError> {
            self.run(ProfilesCommand::Remove {
                name: name.into(),
                force: true,
            })
        }
        fn rename(&self, from: &str, to: &str) {
            self.run(ProfilesCommand::Rename {
                from: from.into(),
                to: to.into(),
            })
            .unwrap();
        }
        fn names(&self) -> Vec<String> {
            self.cfg().profiles.names().map(|n| n.to_string()).collect()
        }
    }

    #[test]
    fn adopt_names_the_pre_profiles_key_where_it_is() {
        let w = world("adopt");
        pre_profiles(&w);

        w.run(ProfilesCommand::Adopt {
            name: "home".into(),
        })
        .unwrap();
        let cfg = w.cfg();
        assert_eq!(w.names(), ["home"]);
        assert_eq!(w.slot("home"), Slot::Keychain(KEYCHAIN_ACCOUNT.into()));
        assert_eq!(
            w.keys.get(&w.slot("home")).unwrap().unwrap().expose(),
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

    /// A rename is one config write: the key stays where it is, and a new profile of the old
    /// name finds none of it.
    #[test]
    fn a_rename_moves_nothing_and_a_removal_takes_the_key() {
        let w = world("crud");
        add_signed_in(&w, "work", 'w');
        w.run(ProfilesCommand::List).unwrap();
        assert_eq!(w.names(), ["work"]);
        let work = w.slot("work");
        let (reads, writes) = (w.vault_keys.reads(), w.vault_keys.writes());

        w.rename("work", "job");
        assert_eq!(w.names(), ["job"]);
        assert_eq!(w.slot("job"), work);
        assert_eq!(
            (w.vault_keys.reads(), w.vault_keys.writes()),
            (reads, writes)
        );
        w.run(ProfilesCommand::Add {
            name: "work".into(),
        })
        .unwrap();
        assert!(!w.keys.holds(&w.slot("work")).unwrap());
        assert_eq!(
            w.keys.get(&work).unwrap().unwrap().expose(),
            key('w').expose()
        );

        w.remove("job").unwrap();
        assert_eq!(w.names(), ["work"]);
        assert!(!w.keys.holds(&work).unwrap());
    }

    /// A profile 0.3 added is stored under its name, and stays there through a rename.
    #[test]
    fn a_profile_0_3_added_keeps_its_key() {
        let w = world("by-name");
        std::fs::write(
            w.tmp.0.join("config.json"),
            r#"{"profiles": {"work": {"username": "w@example.com"}}}"#,
        )
        .unwrap();
        let entry = Slot::Vault("work/api-key".into());
        w.keys.set(&entry, &key('w')).unwrap();
        assert_eq!(w.slot("work"), entry);
        w.rename("work", "job");
        assert_eq!(w.slot("job"), entry);
        w.remove("job").unwrap();
        assert!(!w.keys.holds(&entry).unwrap());
    }

    /// What no profile has is listed and removed alone.
    #[test]
    fn leftovers_are_the_entries_no_profile_has() {
        let w = world("leftovers");
        add_signed_in(&w, "work", 'w');
        add_signed_in(&w, "gone", 'g');
        let gone = w.stored("gone");
        update(&w.store, |cfg| Ok(cfg.profiles.remove(&name("gone")))).unwrap();
        let host = Host {
            store: &w.store,
            keys: &w.keys,
        };
        let mut found = Leftovers::new(BIN, &host.load().unwrap()).unwrap();
        host.leftovers(&LeftoversArgs::default(), &mut found)
            .unwrap();
        let left = found.list().leftovers;
        assert_eq!(left.len(), 1);
        assert_eq!(&left[0].storage_name, gone.storage());
        host.remove_leftover(&left[0]).unwrap();
        assert!(!w.keys.holds(&slot(&gone)).unwrap());
        assert!(w.keys.holds(&w.slot("work")).unwrap());
    }

    #[test]
    fn an_adopted_profile_renames_without_moving_and_removes_its_item() {
        let w = world("adopted-crud");
        pre_profiles(&w);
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
        assert_eq!(w.slot("main"), Slot::Keychain(KEYCHAIN_ACCOUNT.into()));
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

    /// A sign-in from before profiles: the item, and the config as 0.2 wrote it.
    fn pre_profiles(w: &World) {
        w.keychain.set(KEYCHAIN_ACCOUNT, &key('a')).unwrap();
        std::fs::write(
            w.tmp.0.join("config.json"),
            r#"{"username": "owner@example.com"}"#,
        )
        .unwrap();
    }

    fn add_signed_in(w: &World, name: &str, c: char) {
        w.run(ProfilesCommand::Add { name: name.into() }).unwrap();
        w.keys.set(&w.slot(name), &key(c)).unwrap();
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

        let done = forget(&w.store, &w.keys, &w.stored("work")).unwrap();
        assert_eq!(
            done,
            Forgotten {
                key_removed: true,
                token_removed: false,
                kept_for: vec![UNADOPTED.to_string()],
            }
        );
        assert!(w.keychain.get(KEYCHAIN_ACCOUNT).unwrap().is_some());
        assert!(w
            .keychain
            .get(pk_cli_mcp::HTTP_TOKEN_ACCOUNT)
            .unwrap()
            .is_some());
        assert!(!w.keys.holds(&w.slot("work")).unwrap());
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
        let done = forget(&w.store, &w.keys, &w.stored("home")).unwrap();
        assert!(done.key_removed && !done.token_removed);
        assert_eq!(done.kept_for, ["profile `work`"]);
        assert!(w.keychain.get(KEYCHAIN_ACCOUNT).unwrap().is_none());
        assert!(w.cfg().username.is_none());

        // The last key: the token goes with it.
        let done = forget(&w.store, &w.keys, &w.stored("work")).unwrap();
        assert!(done.key_removed && done.token_removed);
        assert!(done.kept_for.is_empty());
        // Both names stay; forgetting again finds nothing and is not an error.
        assert_eq!(w.names(), ["home", "work"]);
        let again = forget(&w.store, &w.keys, &w.stored("work")).unwrap();
        assert!(!again.key_removed);
    }

    /// Review item 2: the config as an older `lofty` wrote it is kept before the first
    /// write, and no file this version wrote is copied over it.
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
        update(&w.store, |cfg| {
            cfg.base_url = Some("https://api.example.com".into());
            Ok(())
        })
        .unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), before);
    }

    /// Upgrade, roll back to the copy, change settings there, upgrade again: the copy is what
    /// the earlier version left last, also when the write after it fails and is run again.
    #[test]
    fn a_second_upgrade_replaces_the_pre_profiles_copy() {
        let w = world("backup-again");
        let (config, backup) = (w.tmp.0.join("config.json"), w.tmp.0.join(BACKUP_NAME));
        let read = |p: &Path| std::fs::read_to_string(p).unwrap();
        let set = |url: &str| {
            update(&w.store, |cfg| {
                cfg.base_url = Some(url.into());
                Ok(())
            })
        };
        std::fs::write(&config, r#"{"username": "first@example.com"}"#).unwrap();
        set("https://one.example.com").unwrap();
        assert!(read(&backup).contains("first@"));

        std::fs::copy(&backup, &config).unwrap();
        let newer = r#"{"username": "second@example.com"}"#;
        std::fs::write(&config, newer).unwrap();

        // The copy is taken and the write after it does not happen.
        w.store
            .update(|_: &mut Config| {
                back_up_pre_profiles(&w.store)?;
                Err::<(), _>(CliError::Other("stopped".into()))
            })
            .unwrap_err();
        assert_eq!((read(&backup), read(&config)), (newer.into(), newer.into()));

        for url in ["https://two.example.com", "https://three.example.com"] {
            set(url).unwrap();
            assert_eq!(read(&backup), newer);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&backup).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    /// The two command blocks of CHANGELOG's "Rolling back to 0.2.x": there, and back.
    #[cfg(unix)]
    fn rollback_blocks() -> [String; 2] {
        let changelog = include_str!("../CHANGELOG.md");
        let section = changelog
            .split("### Rolling back to 0.2.x")
            .nth(1)
            .and_then(|rest| rest.split("\n## ").next())
            .unwrap();
        let blocks: Vec<String> = section
            .split("```sh\n")
            .skip(1)
            .map(|rest| rest.split("```").next().unwrap().to_string())
            .collect();
        blocks.try_into().expect("one block there, one back")
    }

    /// The documented rollback, there and back, with the documented commands, each run twice:
    /// the profiles, their keys and the adopted one come back as they were, the pre-profiles
    /// copy holds what 0.2 left last, and a second run changes nothing.
    #[cfg(unix)]
    #[test]
    fn the_documented_rollback_gives_the_profiles_back() {
        const BY_0_2: &str =
            r#"{"base_url": "https://api.example.com", "username": "owner@example.com"}"#;
        #[derive(Debug, Clone, Copy, PartialEq)]
        enum Then {
            Writes,
            Forgets,
            OnlyReads,
        }
        let [there, back] = rollback_blocks();
        for with_copy in [true, false] {
            for then in [Then::Writes, Then::Forgets, Then::OnlyReads] {
                let case = format!("copy {with_copy}, 0.2 {then:?}");
                let w = world(&format!("rollback-{with_copy}-{then:?}"));
                // The commands name ~/.config/lofty: a home whose one is the test's directory.
                let home = Scratch::new(&format!("rollback-home-{with_copy}-{then:?}"));
                std::fs::create_dir_all(home.0.join(".config")).unwrap();
                std::os::unix::fs::symlink(&w.tmp.0, home.0.join(".config/lofty")).unwrap();
                // Nothing of the caller's environment, and no installed `lofty` on PATH, so a
                // command added to a block cannot reach the real config or keychain.
                let sh = |block: &str| {
                    let out = std::process::Command::new("/bin/sh")
                        .args(["-c", block])
                        .env_clear()
                        .env("PATH", "/usr/bin:/bin")
                        .env("HOME", &home.0)
                        .output()
                        .unwrap();
                    if !out.status.success() {
                        // Shown by the test harness only when the test fails.
                        eprintln!("{case}: {}", String::from_utf8_lossy(&out.stderr));
                    }
                    out.status.success()
                };
                let read = |file: &str| std::fs::read_to_string(w.tmp.0.join(file)).ok();
                let files = || ["config.json", "config.json.profiles", BACKUP_NAME].map(&read);

                pre_profiles(&w);
                w.run(ProfilesCommand::Adopt {
                    name: "home".into(),
                })
                .unwrap();
                add_signed_in(&w, "work", 'w');
                if !with_copy {
                    std::fs::remove_file(w.tmp.0.join(BACKUP_NAME)).unwrap();
                }
                let (upgraded, copy) = (read("config.json"), read(BACKUP_NAME));
                assert_eq!(copy.is_some(), with_copy);

                assert!(sh(&there), "{case}");
                let old = if with_copy { &copy } else { &upgraded };
                let gone_back = files();
                assert_eq!(gone_back, [old.clone(), upgraded.clone(), copy.clone()]);
                // 0.2 runs, and then the block again: nothing is lost either way.
                assert!(!sh(&there), "{case}");
                assert_eq!(files(), gone_back, "{case}");
                let config = w.tmp.0.join("config.json");
                match then {
                    Then::Writes => std::fs::write(&config, BY_0_2).unwrap(),
                    Then::Forgets => std::fs::remove_file(&config).unwrap(),
                    Then::OnlyReads => {}
                }
                assert!(then == Then::OnlyReads || !sh(&there), "{case}");
                assert_eq!(read("config.json.profiles"), upgraded, "{case}");

                assert!(sh(&back), "{case}");
                // Only a file 0.2 wrote becomes the copy, never one of this version's.
                let kept = match then {
                    Then::Writes => Some(BY_0_2.to_string()),
                    Then::Forgets | Then::OnlyReads => copy,
                };
                let restored = [upgraded, None, kept];
                assert_eq!(files(), restored, "{case}");
                assert!(!sh(&back), "{case}");
                assert_eq!(files(), restored, "{case}");

                assert_eq!(w.names(), ["home", "work"]);
                let cfg = w.cfg();
                assert_eq!(cfg.profiles.legacy_owner(), Some(&name("home")));
                for (profile, c) in [("home", 'a'), ("work", 'w')] {
                    let stored = w.keys.get(&w.slot(profile)).unwrap().unwrap();
                    assert_eq!(stored.expose(), key(c).expose());
                }
                w.run(ProfilesCommand::Add {
                    name: "third".into(),
                })
                .unwrap();
                assert_eq!(read(BACKUP_NAME), restored[2], "{case}");
                assert!(sh(&there), "a later rollback starts afresh: {case}");
            }
        }
    }

    /// A damaged entry is replaced alone by a new sign-in, and one without the vault's key by
    /// the commands its remedy names.
    #[test]
    fn an_unreadable_vault_is_repaired_by_the_commands_the_remedies_name() {
        let w = world("repair");
        for (profile, c) in [("home", 'h'), ("work", 'w')] {
            add_signed_in(&w, profile, c);
        }
        let (home, work) = (w.slot("home"), w.slot("work"));
        let entries = || {
            std::fs::read_dir(w.tmp.0.join("vault"))
                .unwrap()
                .map(|f| f.unwrap().path())
                .filter(|p| p.extension().is_some_and(|e| e == "pkv"))
                .collect::<Vec<_>>()
        };
        // Damage home's: the entry whose removal leaves work's readable.
        let damaged = entries()
            .into_iter()
            .find(|p| {
                let whole = std::fs::read(p).unwrap();
                let mut bad = whole.clone();
                *bad.last_mut().unwrap() ^= 1;
                std::fs::write(p, bad).unwrap();
                let is_home = w.keys.get(&work).is_ok();
                if !is_home {
                    std::fs::write(p, whole).unwrap();
                }
                is_home
            })
            .unwrap();
        assert!(damaged.exists());
        let e = w.keys.of(&w.stored("home")).err().unwrap();
        assert_eq!(e.reason(), Some(Reason::CredentialUnreadable));
        assert!(
            e.to_string()
                .contains("`lofty --profile home auth login --overwrite`"),
            "{e}"
        );
        assert!(w.keys.holds(&home).unwrap(), "seen without decrypting");
        store_key(&w.store, &w.keys, &w.stored("home"), &key('n')).unwrap();
        assert_eq!(
            w.keys.get(&home).unwrap().unwrap().expose(),
            key('n').expose()
        );

        // The vault's key is gone, seen by a process that has not cached it.
        w.vault_keys.forget();
        let fresh = || {
            Keys::new(
                Arc::clone(&w.keychain),
                Vault::new(Arc::clone(&w.vault_keys), w.tmp.0.join("vault")),
            )
        };
        let e = store_key(&w.store, &fresh(), &w.stored("home"), &key('n')).unwrap_err();
        assert_eq!(e.reason(), Some(KEY_UNUSABLE));
        for part in ["auth logout --forget`", "auth login`", "vault"] {
            assert!(e.to_string().contains(part), "{e}");
        }
        for profile in ["home", "work"] {
            forget(&w.store, &fresh(), &w.stored(profile)).unwrap();
        }
        store_key(&w.store, &fresh(), &w.stored("home"), &key('z')).unwrap();
        assert_eq!(
            fresh().get(&home).unwrap().unwrap().expose(),
            key('z').expose()
        );
    }

    /// A keychain whose reads wait on a dialog until it is answered.
    #[derive(Default)]
    struct Dialog {
        items: MemoryKeys,
        answered: Mutex<bool>,
        bell: std::sync::Condvar,
        asked: std::sync::atomic::AtomicUsize,
        read: std::sync::atomic::AtomicUsize,
    }

    impl Dialog {
        fn asked(&self) -> usize {
            self.asked.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn answer(&self) {
            *self.answered.lock().unwrap() = true;
            self.bell.notify_all();
        }
    }

    impl KeyStore for Dialog {
        fn get(&self, account: &str) -> Result<Option<Secret>, CliError> {
            self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut answered = self.answered.lock().unwrap();
            while !*answered {
                answered = self.bell.wait(answered).unwrap();
            }
            let item = self.items.get(account);
            self.read.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            item
        }
        fn set(&self, account: &str, value: &Secret) -> Result<(), CliError> {
            self.items.set(account, value)
        }
        fn delete(&self, account: &str) -> Result<bool, CliError> {
            self.items.delete(account)
        }
    }

    /// A server's read, of the vault's key or of an adopted key, fails within its bound while
    /// a dialog is open, asks once however many calls come, and serves the answer.
    #[test]
    fn a_servers_key_read_is_bounded_and_asks_once() {
        for adopted in [false, true] {
            let tmp = Scratch::new(&format!("bounded-{adopted}"));
            let dialog = Arc::new(Dialog::default());
            let slot = if adopted {
                Slot::Keychain(KEYCHAIN_ACCOUNT.into())
            } else {
                Slot::Vault("home/api-key".into())
            };
            let keys = |dialog: &Arc<Dialog>| {
                Keys::new(
                    Arc::clone(dialog),
                    Vault::new(Arc::clone(dialog), tmp.0.join("vault")),
                )
            };
            *dialog.answered.lock().unwrap() = true;
            keys(&dialog).set(&slot, &key('h')).unwrap();
            *dialog.answered.lock().unwrap() = false;
            let before = dialog.asked();

            // Long enough that a slow machine still takes the answer while it is recent.
            let server = keys(&dialog).bounded(Duration::from_millis(500));
            for _ in 0..3 {
                let e = server.get(&slot).err().unwrap();
                assert_eq!(e.reason(), Some(Reason::KeyNotRead), "{e}");
            }
            assert_eq!(dialog.asked() - before, 1);
            dialog.answer();
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let stored = loop {
                match server.get(&slot) {
                    Ok(stored) => break stored.unwrap(),
                    Err(e) => assert!(std::time::Instant::now() < deadline, "{e}"),
                }
                std::thread::sleep(Duration::from_millis(5));
            };
            assert_eq!(stored.expose(), key('h').expose());
            assert_eq!(dialog.asked() - before, 1);
            server.get(&slot).unwrap().unwrap();
            // The vault's key is kept; an adopted key is read on each call, so a new one
            // applies on the next.
            assert_eq!(dialog.asked() - before, 1 + usize::from(adopted));
        }
    }

    /// An answer that came while no call was waiting, and is old by the next one, is not used:
    /// the key it holds may have been replaced or removed since.
    #[test]
    fn an_old_late_answer_is_read_again() {
        for replaced in [true, false] {
            let tmp = Scratch::new(&format!("late-{replaced}"));
            let dialog = Arc::new(Dialog::default());
            let slot = Slot::Keychain(KEYCHAIN_ACCOUNT.into());
            let keys = || {
                Keys::new(
                    Arc::clone(&dialog),
                    Vault::new(Arc::clone(&dialog), tmp.0.join("vault")),
                )
            };
            keys().set(&slot, &key('h')).unwrap();
            let wait = Duration::from_millis(50);
            let server = keys().bounded(wait);
            server.get(&slot).err().unwrap();

            // The dialog is answered with the old key, and no call takes the answer.
            dialog.answer();
            let deadline = Instant::now() + Duration::from_secs(5);
            while dialog.read.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                assert!(Instant::now() < deadline, "the read never answered");
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(wait * 4);

            // Meanwhile `auth login --overwrite`, or `auth logout --forget`.
            if replaced {
                keys().set(&slot, &key('n')).unwrap();
            } else {
                assert!(keys().delete(&slot).unwrap());
            }
            let now = server.get(&slot).unwrap();
            assert_eq!(
                now.map(|k| k.expose().to_string()),
                replaced.then(|| key('n').expose().to_string())
            );
        }
    }

    /// CHANGELOG, "To leave 0.3 for good": what clearing the added profiles leaves.
    #[test]
    fn leaving_for_good_leaves_only_the_adopted_key() {
        let w = world("leave");
        pre_profiles(&w);
        w.run(ProfilesCommand::Adopt {
            name: "home".into(),
        })
        .unwrap();
        // Forgotten and signed in again, the adopted profile's key is still the item 0.2.x
        // reads, and not a vault entry.
        forget(&w.store, &w.keys, &w.stored("home")).unwrap();
        assert!(w.keychain.get(KEYCHAIN_ACCOUNT).unwrap().is_none());
        store_key(&w.store, &w.keys, &w.stored("home"), &key('n')).unwrap();
        assert_eq!(w.slot("home"), Slot::Keychain(KEYCHAIN_ACCOUNT.into()));
        assert_eq!(w.vault_keys.writes(), 0);
        for (profile, c) in [("work", 'w'), ("third", 't')] {
            add_signed_in(&w, profile, c);
        }
        assert!(w.vault_keys.get("vault-key").unwrap().is_some());
        for profile in ["work", "third"] {
            forget(&w.store, &w.keys, &w.stored(profile)).unwrap();
            w.run(ProfilesCommand::Remove {
                name: profile.into(),
                force: true,
            })
            .unwrap();
        }
        assert_eq!(w.names(), ["home"]);
        assert!(w.vault_keys.get("vault-key").unwrap().is_none());
        let kept = w.keychain.get(KEYCHAIN_ACCOUNT).unwrap().unwrap();
        assert_eq!(kept.expose(), key('n').expose());
        let left = |dir: &Path| {
            let mut files: Vec<String> = std::fs::read_dir(dir)
                .unwrap()
                .map(|f| f.unwrap().file_name().into_string().unwrap())
                .collect();
            files.sort();
            files
        };
        assert!(left(&w.tmp.0.join("vault"))
            .iter()
            .all(|f| !f.ends_with(".pkv")));
        // Every other file is named in those steps.
        for file in left(&w.tmp.0) {
            assert!(
                [
                    "config.json",
                    "config.json.lock",
                    BACKUP_NAME,
                    "profiles.lock",
                    "vault"
                ]
                .contains(&file.as_str()),
                "{file}"
            );
        }
    }

    /// The backup names the account, so a forget or a remove of the adopted profile takes
    /// the username out of it, and deletes a copy that held nothing else.
    #[test]
    fn the_backup_forgets_the_account_with_the_adopted_profile() {
        for (tag, base_url) in [("scrub", Some("https://api.example.com")), ("drop", None)] {
            for by_remove in [false, true] {
                let w = world(&format!("backup-{tag}-{by_remove}"));
                pre_profiles(&w);
                let mut old = serde_json::json!({"username": "owner@example.com"});
                if let Some(url) = base_url {
                    old["base_url"] = url.into();
                }
                std::fs::write(w.tmp.0.join("config.json"), old.to_string()).unwrap();
                w.run(ProfilesCommand::Adopt {
                    name: "home".into(),
                })
                .unwrap();
                add_signed_in(&w, "work", 'w');
                let backup = w.tmp.0.join(BACKUP_NAME);

                // Another profile's forget leaves it alone.
                forget(&w.store, &w.keys, &w.stored("work")).unwrap();
                assert!(std::fs::read_to_string(&backup).unwrap().contains("owner@"));

                if by_remove {
                    w.run(ProfilesCommand::Remove {
                        name: "home".into(),
                        force: true,
                    })
                    .unwrap();
                } else {
                    forget(&w.store, &w.keys, &w.stored("home")).unwrap();
                }
                match base_url {
                    Some(url) => {
                        let left = std::fs::read_to_string(&backup).unwrap();
                        assert!(!left.contains("owner@") && left.contains(url), "{left}");
                    }
                    None => assert!(!backup.exists()),
                }
                let config = std::fs::read_to_string(w.tmp.0.join("config.json")).unwrap();
                assert!(!config.contains("owner@"), "{config}");
            }
        }
    }

    /// A config this version wrote before any profile was added, or after the last one was
    /// removed, is not one from before profiles.
    #[test]
    fn a_new_versions_config_without_profiles_is_never_backed_up() {
        let w = world("backup-new");
        let set = |url: &str| {
            update(&w.store, |cfg| {
                cfg.base_url = Some(url.into());
                Ok(())
            })
            .unwrap()
        };
        set("https://api.example.com");
        set("https://api.example.org");
        assert!(!earlier_sign_in_may_remain(&w.store).unwrap());
        add_signed_in(&w, "work", 'w');
        w.run(ProfilesCommand::Remove {
            name: "work".into(),
            force: true,
        })
        .unwrap();
        set("https://api.example.com");
        assert!(!w.tmp.0.join(BACKUP_NAME).exists());
    }

    #[test]
    fn an_unadopted_earlier_sign_in_shows_until_it_is_adopted() {
        let w = world("unadopted");
        std::fs::write(
            w.tmp.0.join("config.json"),
            r#"{"username": "owner@example.com"}"#,
        )
        .unwrap();
        assert!(earlier_sign_in_may_remain(&w.store).unwrap());
        w.run(ProfilesCommand::Add {
            name: "work".into(),
        })
        .unwrap();
        assert_eq!(w.keychain.reads(), 0, "the file alone is read");
        assert!(earlier_sign_in_may_remain(&w.store).unwrap());
        w.keychain.set(KEYCHAIN_ACCOUNT, &key('a')).unwrap();
        w.run(ProfilesCommand::Adopt {
            name: "home".into(),
        })
        .unwrap();
        assert!(!earlier_sign_in_may_remain(&w.store).unwrap());
    }

    /// Run `command` while another one holds the key lock, and `write` just before that one
    /// lets go: `command` waits, then sees the write.
    fn behind_a_holder<R>(
        w: &World,
        write: impl FnOnce() + Send,
        command: impl FnOnce() -> R,
    ) -> R {
        let (held, is_held) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            s.spawn(move || {
                lock(&w.store)
                    .unwrap()
                    .hold(|| {
                        held.send(()).unwrap();
                        std::thread::sleep(std::time::Duration::from_millis(300));
                        write();
                        Ok(())
                    })
                    .unwrap();
            });
            is_held.recv().unwrap();
            command()
        })
    }

    /// A key a sign-in was storing when its profile was renamed is the renamed one's.
    #[test]
    fn a_key_stored_after_a_rename_is_the_renamed_profiles() {
        let w = world("rename-behind");
        add_signed_in(&w, "work", 'o');
        let signing_in = w.stored("work");
        w.rename("work", "job");
        store_key(&w.store, &w.keys, &signing_in, &key('n')).unwrap();
        let job = w.keys.of(&w.stored("job")).unwrap().unwrap();
        assert_eq!(job.expose(), key('n').expose());
    }

    /// A key that is not given stops a sign-in before the new one is asked for, with the
    /// remedy of that and not of a lost one, and a removal or a forget needs none.
    #[test]
    fn a_key_that_is_not_given_stops_a_sign_in_and_no_removal() {
        use pk_cli_auth::vault::Refusal;
        for how in Refusal::ALL {
            let w = world(&format!("refused-{how:?}"));
            add_signed_in(&w, "work", 'w');
            add_signed_in(&w, "home", 'h');
            w.vault_keys.refuse(how);
            let vault = Vault::new(Arc::clone(&w.vault_keys), w.tmp.0.join("vault"));
            let keys = Keys::new(Arc::clone(&w.keychain), vault);
            let work = w.stored("work");
            for e in [
                keys.before_signin(&work).unwrap_err(),
                keys.of(&work).err().unwrap(),
                store_key(&w.store, &keys, &work, &key('n')).unwrap_err(),
            ] {
                assert!(e.key_not_given(), "{how:?}: {e}");
                assert!(!e.to_string().contains("--forget"), "{e}");
            }
            forget(&w.store, &keys, &work).unwrap();
            let host = Host {
                store: &w.store,
                keys: &keys,
            };
            let remove = ProfilesCommand::Remove {
                name: "home".into(),
                force: true,
            };
            run(&remove, &host, &json()).unwrap();
            assert_eq!(w.names(), ["work"]);
            w.vault_keys.reconnect();
            assert!(w.keys.vault.names().unwrap().is_empty());
        }
    }

    /// The vault's key goes with its last entry; an entry no profile names keeps it, and
    /// the connector token.
    #[test]
    fn forget_clears_the_vault_key_only_with_the_last_entry() {
        const VAULT_KEY: &str = "vault-key";
        let w = world("vault-key");
        w.keychain
            .set(pk_cli_mcp::HTTP_TOKEN_ACCOUNT, &token())
            .unwrap();
        add_signed_in(&w, "work", 'w');
        let stray = Slot::Vault("moved/api-key".into());
        w.keys.set(&stray, &key('m')).unwrap();

        let done = forget(&w.store, &w.keys, &w.stored("work")).unwrap();
        assert_eq!(done.kept_for, [UNNAMED]);
        assert!(done.key_removed && !done.token_removed);
        assert!(w.vault_keys.get(VAULT_KEY).unwrap().is_some());
        assert!(w.keys.get(&stray).unwrap().is_some());

        w.keys.delete(&stray).unwrap();
        let done = forget(&w.store, &w.keys, &w.stored("work")).unwrap();
        assert!(done.kept_for.is_empty() && done.token_removed);
        assert!(w.vault_keys.get(VAULT_KEY).unwrap().is_none());
    }

    #[test]
    fn a_remove_takes_the_key_a_sign_in_was_storing() {
        let w = world("remove-behind");
        add_signed_in(&w, "work", 'o');
        let work = w.slot("work");
        w.keys.delete(&work).unwrap();
        behind_a_holder(
            &w,
            || w.keys.set(&work, &key('n')).unwrap(),
            || {
                w.run(ProfilesCommand::Remove {
                    name: "work".into(),
                    force: true,
                })
            },
        )
        .unwrap();
        assert!(!w.keys.holds(&work).unwrap());
    }

    /// The forget of the last key known waits for a sign-in storing another, and then keeps
    /// the connector token that one still needs.
    #[test]
    fn a_forget_sees_the_key_a_sign_in_was_storing() {
        let w = world("forget-behind");
        add_signed_in(&w, "home", 'h');
        w.run(ProfilesCommand::Add {
            name: "work".into(),
        })
        .unwrap();
        w.keychain
            .set(pk_cli_mcp::HTTP_TOKEN_ACCOUNT, &token())
            .unwrap();
        let work = w.slot("work");
        let done = behind_a_holder(
            &w,
            || w.keys.set(&work, &key('n')).unwrap(),
            || forget(&w.store, &w.keys, &w.stored("home")),
        )
        .unwrap();
        assert_eq!(done.kept_for, ["profile `work`"]);
        assert!(!done.token_removed);
        assert!(w.keys.holds(&work).unwrap());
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
        // An entry under its storage name too, so the vault step has work to do.
        let entry = Slot::Vault(w.stored("home").storage().entry(ENTRY).into());
        w.keys.set(&entry, &key('v')).unwrap();

        w.keychain.cut_off();
        let remove = || {
            w.run(ProfilesCommand::Remove {
                name: "home".into(),
                force: true,
            })
        };
        assert!(remove().is_err());
        assert!(!w.keys.holds(&entry).unwrap());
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

    /// A keychain during whose deletes another command writes the config.
    struct Meanwhile {
        keys: Arc<MemoryKeys>,
        write: Box<dyn Fn() + Send + Sync>,
    }

    impl KeyStore for Meanwhile {
        fn get(&self, account: &str) -> Result<Option<Secret>, CliError> {
            self.keys.get(account)
        }
        fn set(&self, account: &str, value: &Secret) -> Result<(), CliError> {
            self.keys.set(account, value)
        }
        fn delete(&self, account: &str) -> Result<bool, CliError> {
            (self.write)();
            self.keys.delete(account)
        }
        fn get_quiet(&self, account: &str) -> Result<QuietRead, CliError> {
            self.keys.get_quiet(account)
        }
    }

    /// `w` with the adopted profile `home`, and `write` run by "another command" whenever
    /// the keychain deletes something. That command times out, and the test fails, if the
    /// config's lock is held across the keychain call.
    fn interrupted(
        w: &World,
        write: impl Fn(&mut Config) -> Result<(), CliError> + Send + Sync + 'static,
    ) -> Keys {
        pre_profiles(w);
        w.run(ProfilesCommand::Adopt {
            name: "home".into(),
        })
        .unwrap();
        let store = ConfigStore::new(BIN)
            .with_override(Some(w.tmp.0.join("config.json")))
            .with_lock_dir(&w.tmp.0)
            .with_lock_wait(std::time::Duration::from_millis(200));
        Keys::new(
            Meanwhile {
                keys: Arc::clone(&w.keychain),
                write: Box::new(move || update(&store, &write).unwrap()),
            },
            Vault::new(Arc::clone(&w.vault_keys), w.tmp.0.join("vault")),
        )
    }

    fn other_write(cfg: &mut Config) -> Result<(), CliError> {
        cfg.base_url = Some("https://api.example.com".into());
        cfg.profiles.add(name("added"));
        Ok(())
    }

    #[test]
    fn a_config_write_during_a_forgets_keychain_work_is_kept() {
        let w = world("forget-race");
        let keys = interrupted(&w, other_write);
        forget(&w.store, &keys, &w.stored("home")).unwrap();
        assert_eq!(w.names(), ["added", "home"]);
        let cfg = w.cfg();
        assert_eq!(cfg.base_url.as_deref(), Some("https://api.example.com"));
        assert!(cfg.username.is_none());
    }

    #[test]
    fn a_config_write_during_a_removes_keychain_work_is_kept() {
        let w = world("remove-race");
        let keys = interrupted(&w, other_write);
        let host = Host {
            store: &w.store,
            keys: &keys,
        };
        let remove = ProfilesCommand::Remove {
            name: "home".into(),
            force: true,
        };
        run(&remove, &host, &json()).unwrap();
        assert_eq!(w.names(), ["added"]);
        let cfg = w.cfg();
        assert_eq!(cfg.base_url.as_deref(), Some("https://api.example.com"));
        assert!(cfg.username.is_none());
    }

    /// Another profile whose entry in the config does not read stops a forget before anything
    /// goes: what is left could not be told afterwards.
    #[test]
    fn a_forget_stops_at_another_profile_that_does_not_read() {
        let w = world("forget-unreadable");
        add_signed_in(&w, "work", 'w');
        let config = w.tmp.0.join("config.json");
        let mut file: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        file["profiles"]["work"]["username"] = "w@example.com".into();
        file["profiles"]["other"] = serde_json::json!({"storage_name": "../not one"});
        std::fs::write(&config, file.to_string()).unwrap();
        let work = w.stored("work");
        let e = forget(&w.store, &w.keys, &work).unwrap_err();
        assert!(e.message().contains("`other`"), "{e}");
        assert!(w.keys.holds(&slot(&work)).unwrap());
        let name = username(&w.cfg(), work.name()).unwrap();
        assert_eq!(name.as_deref(), Some("w@example.com"));
    }

    #[test]
    fn a_forget_follows_a_rename_and_says_a_removal() {
        for removed in [false, true] {
            let w = world(&format!("forget-renamed-{removed}"));
            let keys = interrupted(&w, move |cfg| {
                if removed {
                    cfg.profiles.remove(&name("home"));
                } else if cfg.profiles.contains(&name("home")) {
                    cfg.profiles.rename(&name("home"), &name("main"))?;
                }
                Ok(())
            });
            let done = forget(&w.store, &keys, &w.stored("home"));
            if removed {
                assert_eq!(done.unwrap_err().exit_code(), 1);
                assert!(w.names().is_empty());
            } else {
                assert!(done.unwrap().key_removed);
                assert_eq!(w.names(), ["main"]);
                assert!(w.cfg().username.is_none());
            }
        }
    }

    /// A sign-in checks again, once the key is in hand, that the profile is as it was.
    #[test]
    fn a_key_is_not_stored_for_a_profile_gone_meanwhile() {
        let w = world("login-race");
        w.run(ProfilesCommand::Add {
            name: "work".into(),
        })
        .unwrap();
        let (work, signing_in) = (w.slot("work"), w.stored("work"));
        store_key(&w.store, &w.keys, &signing_in, &key('w')).unwrap();
        assert!(w.keys.holds(&work).unwrap());

        w.run(ProfilesCommand::Remove {
            name: "work".into(),
            force: true,
        })
        .unwrap();
        // Also when one of its name was added since.
        for again in [false, true] {
            if again {
                w.run(ProfilesCommand::Add {
                    name: "work".into(),
                })
                .unwrap();
            }
            let e = store_key(&w.store, &w.keys, &signing_in, &key('w')).unwrap_err();
            assert_eq!(e.exit_code(), 1);
            assert!(!w.keys.holds(&work).unwrap());
        }
    }

    #[test]
    fn unsetting_the_adopted_profiles_username_clears_the_earlier_one() {
        let w = world("unset-username");
        pre_profiles(&w);
        w.run(ProfilesCommand::Adopt {
            name: "home".into(),
        })
        .unwrap();
        update(&w.store, |cfg| set_username(cfg, &name("home"), None)).unwrap();
        assert_eq!(username(&w.cfg(), &name("home")).unwrap(), None);
        // Still the adopted profile: its key is where it was.
        assert_eq!(w.cfg().profiles.legacy_owner(), Some(&name("home")));
    }
}
