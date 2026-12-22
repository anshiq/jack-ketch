use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::{Key, Keychain, SecretError};

const SETTING_BACKEND: &str = "credential_keystore";
const SETTING_ACTIVE: &str = "credential_keystore_active";
const AVAILABILITY_TTL: Duration = Duration::from_secs(30);

pub trait SettingStore: Send + Sync {
    fn setting(&self, key: &str) -> Result<Option<String>, String>;

    fn set_setting(&self, key: &str, value_json: &str) -> Result<(), String>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Auto,
    File,
    Keychain,
}

impl Backend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::File => "file",
            Self::Keychain => "keychain",
        }
    }

    pub fn parse(value: &str) -> Result<Self, SecretError> {
        match value {
            "auto" => Ok(Self::Auto),
            "file" => Ok(Self::File),
            "keychain" => Ok(Self::Keychain),
            _ => Err(SecretError::Invalid("backend must be auto, file or keychain".into())),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeystoreStatus {
    pub backend: String,
    pub active: String,
    pub keychain_available: bool,
    pub keychain_tool: Option<String>,
    pub keychain_error: Option<String>,
    pub key_path: PathBuf,
}

#[derive(Default)]
struct State {
    key: Option<Key>,
    checked: Option<(Instant, bool, Option<&'static str>, Option<String>)>,
}

pub struct KeyManager<S: SettingStore> {
    settings: S,
    file: PathBuf,
    keychain: Keychain,
    state: Mutex<State>,
}

impl<S: SettingStore> KeyManager<S> {
    pub fn new(data_dir: &Path, settings: S, keychain: Keychain) -> Self {
        let keychain = if std::env::var_os("JACK_KETCH_NO_KEYCHAIN").is_some() { Keychain::disabled() } else { keychain };
        Self { settings, file: data_dir.join("credentials.key"), keychain, state: Mutex::new(State::default()) }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn setting(&self, key: &str) -> Option<String> {
        let raw = self.settings.setting(key).ok().flatten()?;
        let value = raw.trim().trim_matches('"').to_owned();
        (!value.is_empty()).then_some(value)
    }

    fn persist(&self, key: &str, value: &str) -> Result<(), SecretError> {
        self.settings.set_setting(key, &format!("\"{value}\"")).map_err(SecretError::Settings)
    }

    fn backend(&self) -> Backend {
        self.setting(SETTING_BACKEND).and_then(|value| Backend::parse(&value).ok()).unwrap_or(Backend::Auto)
    }

    fn keychain_state(&self, state: &mut State) -> (bool, Option<&'static str>, Option<String>) {
        if let Some((at, ok, tool, err)) = &state.checked
            && at.elapsed() < AVAILABILITY_TTL
        {
            return (*ok, *tool, err.clone());
        }
        let (ok, tool, err) = self.keychain.availability();
        state.checked = Some((Instant::now(), ok, tool, err.clone()));
        (ok, tool, err)
    }

    fn active(&self) -> Option<Backend> {
        match self.setting(SETTING_ACTIVE) {
            Some(value) => Backend::parse(&value).ok(),
            None => self.load_file().is_ok().then_some(Backend::File),
        }
    }

    fn resolve(&self, state: &mut State, backend: Backend) -> Result<Backend, SecretError> {
        let (available, _, reason) = self.keychain_state(state);
        match backend {
            Backend::File => Ok(Backend::File),
            Backend::Keychain if available => Ok(Backend::Keychain),
            Backend::Keychain => {
                Err(SecretError::KeyUnavailable(format!("the OS keychain is not available: {}", reason.unwrap_or_default())))
            }
            Backend::Auto => Ok(if available { Backend::Keychain } else { Backend::File }),
        }
    }

    fn load(&self, backend: Backend) -> Result<Key, SecretError> {
        match backend {
            Backend::Keychain => self.keychain.load(),
            Backend::File | Backend::Auto => self.load_file(),
        }
    }

    fn store(&self, backend: Backend, key: &Key) -> Result<(), SecretError> {
        match backend {
            Backend::Keychain => self.keychain.store(key),
            Backend::File | Backend::Auto => self.store_file(key),
        }
    }

    fn remove(&self, backend: Backend) {
        match backend {
            Backend::Keychain => {
                let _ = self.keychain.remove();
            }
            Backend::File | Backend::Auto => {
                let _ = std::fs::remove_file(&self.file);
            }
        }
    }

    fn load_file(&self) -> Result<Key, SecretError> {
        match std::fs::read_to_string(&self.file) {
            Ok(text) => Key::from_hex(&text),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(SecretError::KeyNotFound),
            Err(err) => Err(SecretError::Io(err.to_string())),
        }
    }

    fn store_file(&self, key: &Key) -> Result<(), SecretError> {
        if let Some(parent) = self.file.parent() {
            std::fs::create_dir_all(parent).map_err(|err| SecretError::Io(err.to_string()))?;
        }
        let temporary = self.file.with_extension("key.tmp");
        write_private(&temporary, format!("{}\n", key.to_hex()).as_bytes())?;
        std::fs::rename(&temporary, &self.file).map_err(|err| SecretError::Io(err.to_string()))
    }

    pub fn key(&self) -> Result<Key, SecretError> {
        let mut state = self.lock();
        if let Some(key) = &state.key {
            return Ok(key.clone());
        }
        let backend = self.backend();
        let Some(active) = self.active() else {
            let target = self.resolve(&mut state, backend).unwrap_or(Backend::File);
            let key = Key::generate()?;
            self.store(target, &key)?;
            self.persist(SETTING_ACTIVE, target.as_str())?;
            state.key = Some(key.clone());
            return Ok(key);
        };
        let key = self.load(active)?;
        if active == Backend::File
            && backend == Backend::Auto
            && self.keychain_state(&mut state).0
            && self.keychain.store(&key).is_ok()
            && self.keychain.load().is_ok_and(|stored| stored == key)
        {
            let _ = self.persist(SETTING_ACTIVE, Backend::Keychain.as_str());
            self.remove(Backend::File);
        }
        state.key = Some(key.clone());
        Ok(key)
    }

    pub fn status(&self) -> KeystoreStatus {
        let mut state = self.lock();
        let (available, tool, error) = self.keychain_state(&mut state);
        KeystoreStatus {
            backend: self.backend().as_str().to_owned(),
            active: self.active().map_or("none", Backend::as_str).to_owned(),
            keychain_available: available,
            keychain_tool: tool.map(str::to_owned),
            keychain_error: error,
            key_path: self.file.clone(),
        }
    }

    pub fn set_backend(&self, backend: Backend) -> Result<KeystoreStatus, SecretError> {
        {
            let mut state = self.lock();
            state.checked = None;
            let active = self.active();
            let key = active.map(|active| self.load(active)).transpose()?;
            let target = self.resolve(&mut state, backend)?;
            if let (Some(key), Some(active)) = (key, active)
                && target != active
            {
                self.store(target, &key)?;
                if !self.load(target).is_ok_and(|stored| stored == key) {
                    return Err(SecretError::Invalid("the key could not be verified in the new backend; nothing was changed".into()));
                }
                self.persist(SETTING_ACTIVE, target.as_str())?;
                self.remove(active);
            }
            self.persist(SETTING_BACKEND, backend.as_str())?;
        }
        Ok(self.status())
    }

    pub fn reset(&self) -> Result<(), SecretError> {
        let mut state = self.lock();
        let backend = self.backend();
        let target = self.resolve(&mut state, backend).unwrap_or(Backend::File);
        let key = Key::generate()?;
        self.store(target, &key)?;
        self.persist(SETTING_ACTIVE, target.as_str())?;
        self.remove(if target == Backend::File { Backend::Keychain } else { Backend::File });
        state.key = Some(key);
        Ok(())
    }

    pub fn key_path(&self) -> &Path {
        &self.file
    }
}

fn write_private(path: &Path, contents: &[u8]) -> Result<(), SecretError> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .map_err(|err| SecretError::Io(err.to_string()))?;
        file.write_all(contents).map_err(|err| SecretError::Io(err.to_string()))
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, contents).map_err(|err| SecretError::Io(err.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CommandOutput, CommandRunner, KeychainOs};
    use std::collections::HashMap;
    use std::sync::Arc;

    #[derive(Default)]
    struct MemorySettings(Mutex<HashMap<String, String>>);

    impl SettingStore for &MemorySettings {
        fn setting(&self, key: &str) -> Result<Option<String>, String> {
            Ok(self.0.lock().expect("lock").get(key).cloned())
        }
        fn set_setting(&self, key: &str, value_json: &str) -> Result<(), String> {
            self.0.lock().expect("lock").insert(key.to_owned(), value_json.to_owned());
            Ok(())
        }
    }

    #[derive(Default)]
    struct FakeSecretTool {
        installed: bool,
        stored: Mutex<Option<String>>,
    }

    impl CommandRunner for FakeSecretTool {
        fn available(&self, _program: &str) -> bool {
            self.installed
        }
        fn run(&self, stdin: Option<&[u8]>, _program: &str, args: &[&str], _timeout: Duration) -> Result<CommandOutput, SecretError> {
            let mut stored = self.stored.lock().expect("lock");
            Ok(match (args[0], args.last().copied()) {
                ("lookup", Some("availability-probe")) => CommandOutput { code: 1, ..CommandOutput::default() },
                ("lookup", _) => match stored.as_ref() {
                    Some(secret) => CommandOutput { stdout: secret.clone().into_bytes(), ..CommandOutput::default() },
                    None => CommandOutput { code: 1, ..CommandOutput::default() },
                },
                ("store", _) => {
                    *stored = stdin.map(|input| String::from_utf8_lossy(input).into_owned());
                    CommandOutput::default()
                }
                ("clear", _) => {
                    *stored = None;
                    CommandOutput::default()
                }
                _ => CommandOutput { code: 2, ..CommandOutput::default() },
            })
        }
    }

    struct Fixture {
        dir: PathBuf,
        settings: MemorySettings,
        tool: Arc<FakeSecretTool>,
    }

    impl Fixture {
        fn new(name: &str, keychain_installed: bool) -> Self {
            let dir = std::env::temp_dir().join(format!("jk-secrets-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Self {
                dir,
                settings: MemorySettings::default(),
                tool: Arc::new(FakeSecretTool { installed: keychain_installed, ..FakeSecretTool::default() }),
            }
        }

        fn manager(&self) -> KeyManager<&MemorySettings> {
            KeyManager::new(&self.dir, &self.settings, Keychain::new(self.tool.clone(), KeychainOs::Linux))
        }

        fn active(&self) -> Option<String> {
            self.settings.0.lock().expect("lock").get(SETTING_ACTIVE).cloned()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn generates_a_file_key_without_a_keychain_and_reuses_it() {
        let fixture = Fixture::new("file", false);
        let first = fixture.manager().key().expect("generated");
        assert_eq!(fixture.active().as_deref(), Some("\"file\""));
        let on_disk = std::fs::read_to_string(fixture.dir.join("credentials.key")).expect("written");
        assert_eq!(on_disk, format!("{}\n", first.to_hex()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(fixture.dir.join("credentials.key")).expect("meta").permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(fixture.manager().key().expect("reloaded"), first);
    }

    #[test]
    fn existing_go_key_file_is_used_even_without_settings() {
        let fixture = Fixture::new("legacy", false);
        std::fs::create_dir_all(&fixture.dir).expect("dir");
        let key = Key::from_bytes([42; 32]);
        std::fs::write(fixture.dir.join("credentials.key"), format!("{}\n", key.to_hex())).expect("legacy key");
        assert_eq!(fixture.manager().key().expect("loads"), key);
        assert_eq!(fixture.manager().status().active, "file");
    }

    #[test]
    fn auto_backend_moves_a_file_key_into_the_keychain() {
        let fixture = Fixture::new("promote", true);
        std::fs::create_dir_all(&fixture.dir).expect("dir");
        let key = Key::from_bytes([7; 32]);
        std::fs::write(fixture.dir.join("credentials.key"), key.to_hex()).expect("key file");
        assert_eq!(fixture.manager().key().expect("loads"), key);
        assert_eq!(fixture.active().as_deref(), Some("\"keychain\""));
        assert!(!fixture.dir.join("credentials.key").exists());
        assert_eq!(fixture.manager().key().expect("from keychain"), key);
    }

    #[test]
    fn switching_backends_carries_the_key() {
        let fixture = Fixture::new("switch", true);
        let manager = fixture.manager();
        let key = manager.key().expect("generated in keychain");
        assert_eq!(manager.status().active, "keychain");
        let status = manager.set_backend(Backend::File).expect("moved to file");
        assert_eq!((status.backend.as_str(), status.active.as_str()), ("file", "file"));
        assert_eq!(fixture.manager().key().expect("from file"), key);
        assert!(fixture.tool.stored.lock().expect("lock").is_none());
    }

    #[test]
    fn keychain_backend_requires_an_available_keychain() {
        let fixture = Fixture::new("nokeychain", false);
        assert!(matches!(fixture.manager().set_backend(Backend::Keychain), Err(SecretError::KeyUnavailable(_))));
        let status = fixture.manager().status();
        assert!(!status.keychain_available);
        assert_eq!(status.keychain_error.as_deref(), Some("secret-tool is not installed"));
    }

    #[test]
    fn reset_replaces_the_key() {
        let fixture = Fixture::new("reset", false);
        let manager = fixture.manager();
        let before = manager.key().expect("generated");
        manager.reset().expect("reset");
        let after = manager.key().expect("new key");
        assert_ne!(before, after);
        assert_eq!(fixture.manager().key().expect("persisted"), after);
    }

    #[test]
    fn malformed_key_file_is_reported() {
        let fixture = Fixture::new("malformed", false);
        std::fs::create_dir_all(&fixture.dir).expect("dir");
        std::fs::write(fixture.dir.join("credentials.key"), "not hex").expect("bad key");
        (&fixture.settings).set_setting(SETTING_ACTIVE, "\"file\"").expect("setting");
        assert!(matches!(fixture.manager().key(), Err(SecretError::Malformed(_))));
    }
}
