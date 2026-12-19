//! Per-user XDG Autostart registration for the Linux desktop.
use super::{
    AUTOSTART_ARG, LaunchAtLoginProblem as Problem, LaunchAtLoginState as State, LaunchAtLoginStatus as Status,
};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

fn config_dir(xdg: Option<PathBuf>, home: Option<PathBuf>) -> Option<PathBuf> {
    xdg.filter(|p| p.is_absolute())
        .or_else(|| home.filter(|p| p.is_absolute()).map(|p| p.join(".config")))
}

fn directory() -> Result<PathBuf, Problem> {
    config_dir(
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from),
        std::env::home_dir(),
    )
    .map(|dir| dir.join("autostart"))
    .ok_or(Problem::SystemUnavailable)
}

// First quote the Exec argument, then escape backslashes for the desktop file's
// string parser. A literal percent must survive field-code expansion.
fn command(exe: &Path) -> Result<String, Problem> {
    let path = exe.to_str().ok_or(Problem::InvalidRunEntry)?;
    if !exe.is_absolute() || path.contains('=') || path.chars().any(char::is_control) {
        return Err(Problem::InvalidRunEntry);
    }
    let mut quoted = String::new();
    for c in path.chars() {
        match c {
            '"' | '`' | '$' | '\\' => quoted.push('\\'),
            '%' => quoted.push('%'),
            _ => {}
        }
        quoted.push(c);
    }
    Ok(format!("\"{}\" {AUTOSTART_ARG}", quoted.replace('\\', "\\\\")))
}

struct Entry {
    path: PathBuf,
    exec: String,
}

impl Entry {
    fn current() -> Result<Self, Problem> {
        // The Linux UI runs the agent as `oink --service`. Never register the
        // command-line agent or a development test binary as the desktop UI.
        let exe = std::env::current_exe().map_err(|_| Problem::SystemUnavailable)?;
        if !exe.file_name().is_some_and(|name| name == "oink") {
            return Err(Problem::MainAppRequired);
        }
        Ok(Self {
            path: directory()?.join("com.hachiwii.oink.ui.desktop"),
            exec: command(&exe)?,
        })
    }

    fn contents(&self) -> String {
        format!(
            "[Desktop Entry]\nType=Application\nName=Oink\nExec={}\nTerminal=false\n",
            self.exec
        )
    }

    fn inspect(&self, text: &str) -> Status {
        let mut desktop = false;
        let mut exec = None;
        let mut application = false;
        for line in text.lines().map(str::trim) {
            if line.starts_with('[') {
                desktop = line == "[Desktop Entry]";
            } else if desktop && let Some((key, value)) = line.split_once('=') {
                match (key.trim(), value.trim()) {
                    ("Hidden", "true") | ("X-GNOME-Autostart-enabled", "false") => {
                        return Status::new(State::Disabled, None);
                    }
                    ("Type", "Application") => application = true,
                    ("Exec", value) => exec = Some(value),
                    _ => {}
                }
            }
        }
        match exec {
            Some(value) if application && value == self.exec => Status::new(State::Enabled, None),
            Some(value) if application && value.ends_with(" --autostart") => {
                Status::new(State::Disabled, Some(Problem::DifferentInstallation))
            }
            _ => Status::new(State::Disabled, Some(Problem::InvalidRunEntry)),
        }
    }

    fn read(&self) -> io::Result<Status> {
        match fs::read_to_string(&self.path) {
            Ok(text) => Ok(self.inspect(&text)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Status::new(State::Disabled, None)),
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                Ok(Status::new(State::Disabled, Some(Problem::InvalidRunEntry)))
            }
            Err(e) => Err(e),
        }
    }

    fn change(&self, enabled: bool) -> io::Result<Status> {
        if enabled {
            fs::create_dir_all(self.path.parent().expect("entry has a directory"))?;
            oink_foundation::storage::atomic_write(&self.path, self.contents().as_bytes())?;
        } else if let Err(e) = fs::remove_file(&self.path)
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(e);
        }
        self.read()
    }
}

fn failure(error: io::Error) -> Problem {
    tracing::warn!(%error, "XDG autostart operation failed");
    Problem::SystemUnavailable
}

pub(super) fn status() -> Status {
    Entry::current()
        .and_then(|entry| entry.read().map_err(failure))
        .unwrap_or_else(Status::unavailable)
}

pub(super) fn set_enabled(enabled: bool) -> Result<Status, String> {
    Entry::current()
        .and_then(|entry| entry.change(enabled).map_err(failure))
        .map_err(|problem| problem.code().to_owned())
}

pub(super) fn open_system_settings() -> Result<(), String> {
    // The XDG spec provides a directory, with no portable settings URI.
    let dir = directory().map_err(|problem| problem.code().to_owned())?;
    match std::process::Command::new("xdg-open").arg(dir).status() {
        Ok(status) if status.success() => Ok(()),
        _ => Err(Problem::SystemUnavailable.code().into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xdg_config_must_be_absolute() {
        let home = Some(PathBuf::from("/home/test"));
        assert_eq!(config_dir(Some("/xdg".into()), home.clone()), Some("/xdg".into()));
        assert_eq!(
            config_dir(Some("relative".into()), home),
            Some("/home/test/.config".into())
        );
        assert_eq!(config_dir(None, None), None);
    }

    #[test]
    fn exec_escapes_desktop_and_argument_syntax() {
        assert_eq!(
            command(Path::new(r#"/my app/$`"\%f/oink"#)).unwrap(),
            r#""/my app/\\$\\`\\"\\\\%%f/oink" --autostart"#
        );
        assert!(command(Path::new("/tmp/example\nExec=bad")).is_err());
        assert!(command(Path::new("oink")).is_err());
    }

    #[test]
    fn registration_tracks_the_entry_and_desktop_overrides() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("oink-login-{}-{nonce}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let entry = Entry {
            path: root.join("autostart/oink.desktop"),
            exec: command(Path::new("/opt/Oink/oink")).unwrap(),
        };
        assert_eq!(entry.read().unwrap().state, State::Disabled);
        assert!(!entry.path.exists());
        assert_eq!(entry.change(true).unwrap().state, State::Enabled);
        for line in ["Hidden=true", "X-GNOME-Autostart-enabled=false"] {
            fs::write(&entry.path, format!("{}{line}\n", entry.contents())).unwrap();
            assert_eq!(entry.read().unwrap().state, State::Disabled);
        }
        let moved = entry.contents().replace("/opt/", "/srv/");
        assert_eq!(entry.inspect(&moved).problem, Some(Problem::DifferentInstallation));
        assert_eq!(
            entry.inspect("[Desktop Entry]\n").problem,
            Some(Problem::InvalidRunEntry)
        );
        assert_eq!(entry.change(false).unwrap().state, State::Disabled);
        assert!(!entry.path.exists());
        fs::remove_dir_all(root).unwrap();
    }
}
