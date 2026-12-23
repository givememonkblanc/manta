use std::ffi::OsString;
use std::path::PathBuf;

/// Resolves standard XDG (Unix) and AppData (Windows) config and data paths for `rustcode` / `manta`.
#[derive(Debug, Clone)]
pub struct AppPaths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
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
            config_dir: config_base.join("rustcode"),
            data_dir: data_base.join("rustcode"),
        }
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    pub fn global_instructions_file(&self) -> PathBuf {
        self.config_dir.join("RUSTCODE.md")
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
            PathBuf::from("C:\\Users\\manta\\AppData\\Roaming").join("rustcode")
        );
        assert_eq!(
            paths.data_dir,
            PathBuf::from("C:\\Users\\manta\\AppData\\Local").join("rustcode")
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
            PathBuf::from("/home/manta/.config/rustcode")
        );
        assert_eq!(
            paths.data_dir,
            PathBuf::from("/home/manta/.local/share/rustcode")
        );
    }
}
