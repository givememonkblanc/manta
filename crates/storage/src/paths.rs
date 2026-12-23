use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Resolves standard XDG (Unix) and AppData (Windows) config and data paths for `manta`
/// (automatically falling back to legacy `rustcode` directories when present).
#[derive(Debug, Clone)]
pub struct AppPaths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
}

fn resolve_app_dir(base: &Path) -> PathBuf {
    let manta = base.join("manta");
    let legacy = base.join("rustcode");
    if !manta.exists() && legacy.exists() {
        legacy
    } else {
        manta
    }
}

impl AppPaths {
    pub fn resolve() -> Self {
        Self::resolve_with(cfg!(target_os = "windows"), |key| std::env::var_os(key))
    }

    pub(crate) fn resolve_with<F>(is_windows: bool, env: F) -> Self
    where
        F: Fn(&str) -> Option<OsString>,
    {
        let home = env("HOME")
            .or_else(|| env("USERPROFILE"))
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));

        let non_empty_path = |key: &str| {
            env(key)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .filter(|p| is_windows || p.is_absolute())
        };

        let config_base = if is_windows {
            non_empty_path("XDG_CONFIG_HOME")
                .or_else(|| non_empty_path("APPDATA"))
                .unwrap_or_else(|| home.join("AppData").join("Roaming"))
        } else {
            non_empty_path("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"))
        };

        let data_base = if is_windows {
            non_empty_path("XDG_DATA_HOME")
                .or_else(|| non_empty_path("LOCALAPPDATA"))
                .or_else(|| non_empty_path("APPDATA"))
                .unwrap_or_else(|| home.join("AppData").join("Local"))
        } else {
            non_empty_path("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local/share"))
        };

        Self {
            config_dir: resolve_app_dir(&config_base),
            data_dir: resolve_app_dir(&data_base),
        }
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    pub fn global_instructions_file(&self) -> PathBuf {
        let manta = self.config_dir.join("MANTA.md");
        let legacy = self.config_dir.join("RUSTCODE.md");
        if !manta.is_file() && legacy.is_file() {
            legacy
        } else {
            manta
        }
    }

    pub fn sessions_dir(&self) -> PathBuf {
        self.data_dir.join("sessions")
    }

    pub fn checkpoints_dir(&self) -> PathBuf {
        self.data_dir.join("checkpoints")
    }

    pub fn history_file(&self) -> PathBuf {
        self.data_dir.join("history")
    }

    pub fn credentials_file(&self) -> PathBuf {
        self.config_dir.join("credentials.json")
    }

    pub fn ui_state_file(&self) -> PathBuf {
        self.data_dir.join("ui_state.json")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_windows_appdata_when_home_is_absent() {
        let paths = AppPaths::resolve_with(true, |k| match k {
            "USERPROFILE" => Some(OsString::from("C:\\Users\\manta")),
            "APPDATA" => Some(OsString::from("C:\\Users\\manta\\AppData\\Roaming")),
            "LOCALAPPDATA" => Some(OsString::from("C:\\Users\\manta\\AppData\\Local")),
            _ => None,
        });
        assert_eq!(
            paths.config_dir,
            PathBuf::from("C:\\Users\\manta\\AppData\\Roaming").join("manta")
        );
        assert_eq!(
            paths.data_dir,
            PathBuf::from("C:\\Users\\manta\\AppData\\Local").join("manta")
        );
    }

    #[test]
    fn resolves_unix_xdg_defaults() {
        let paths = AppPaths::resolve_with(false, |k| match k {
            "HOME" => Some(OsString::from("/home/manta")),
            _ => None,
        });
        assert_eq!(
            paths.config_dir,
            PathBuf::from("/home/manta/.config/manta")
        );
        assert_eq!(
            paths.data_dir,
            PathBuf::from("/home/manta/.local/share/manta")
        );
    }

    #[test]
    fn falls_back_to_legacy_rustcode_dir_when_present() {
        let root = std::env::temp_dir().join(format!("manta-legacy-paths-{}", uuid::Uuid::new_v4()));
        let legacy_cfg = root.join("cfg").join("rustcode");
        std::fs::create_dir_all(&legacy_cfg).unwrap();
        let cfg_home = root.join("cfg").into_os_string();
        let data_home = root.join("data").into_os_string();
        let paths = AppPaths::resolve_with(false, |k| match k {
            "XDG_CONFIG_HOME" => Some(cfg_home.clone()),
            "XDG_DATA_HOME" => Some(data_home.clone()),
            _ => None,
        });
        assert_eq!(paths.config_dir, legacy_cfg);
        assert_eq!(paths.data_dir, root.join("data").join("manta"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
