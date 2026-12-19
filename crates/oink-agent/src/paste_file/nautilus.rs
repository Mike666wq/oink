//! Linux Nautilus Scripts integration. The resident agent owns the portal session.
use super::*;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

// Keep the script constant: no interpolated arguments, filenames, or shell evaluation.
const SCRIPT: &[u8] = b"#!/bin/sh\nexec /usr/bin/oink --paste-as-file\n";
const NAME: &str = "Oink - Paste as File";

pub fn available() -> bool {
    std::env::var_os("OINK_HOME").is_none()
        && std::env::current_exe().is_ok_and(|exe| exe == Path::new("/usr/bin/oink"))
}

fn script_path() -> io::Result<PathBuf> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::home_dir().map(|home| home.join(".local/share")))
        .ok_or(io::ErrorKind::NotFound)?;
    Ok(data.join("nautilus/scripts").join(NAME))
}

/// Only remove our unmodified script. An existing script, link or directory
/// with the same name belongs to the user and must never be replaced.
fn register(path: &Path, enabled: bool) -> io::Result<()> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    if enabled {
        fs::create_dir_all(parent)?;
    }
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            let ours = meta.is_file() && meta.len() == SCRIPT.len() as u64 && fs::read(path)? == SCRIPT;
            if !ours {
                return if enabled {
                    Err(io::ErrorKind::AlreadyExists.into())
                } else {
                    Ok(())
                };
            }
            if !enabled {
                fs::remove_file(path)?;
            } else if meta.permissions().mode() & 0o100 == 0 {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            return Ok(());
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    if enabled {
        let mut file = tempfile::Builder::new().prefix(".oink-").tempfile_in(parent)?;
        file.write_all(SCRIPT)?;
        file.as_file().set_permissions(fs::Permissions::from_mode(0o700))?;
        file.as_file().sync_all()?;
        file.persist_noclobber(path).map_err(|error| error.error)?;
    }
    Ok(())
}

pub(super) fn apply(enabled: bool) -> io::Result<()> {
    if available() {
        register(&script_path()?, enabled)?;
    }
    Ok(())
}

/// Nautilus runs local scripts in the displayed directory. A remote view may
/// instead run in the home directory, so reject it before considering cwd.
fn destination(uri: &str, cwd: &Path) -> io::Result<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let local = uri
        .strip_prefix("file://")
        .filter(|s| s.starts_with('/'))
        .ok_or(io::ErrorKind::InvalidInput)?;
    let mut bytes = local.bytes();
    let mut decoded = Vec::new();
    while let Some(byte) = bytes.next() {
        match byte {
            b'%' => {
                let mut hex = || {
                    bytes
                        .next()
                        .and_then(|b| char::from(b).to_digit(16))
                        .ok_or(io::ErrorKind::InvalidInput)
                };
                decoded.push((hex()? * 16 + hex()?) as u8);
            }
            b'?' | b'#' => return Err(io::ErrorKind::InvalidInput.into()),
            _ => decoded.push(byte),
        }
    }
    let path = PathBuf::from(std::ffi::OsString::from_vec(decoded)).canonicalize()?;
    if path != cwd || !path.is_dir() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(path)
}

pub fn invoke() -> anyhow::Result<()> {
    anyhow::ensure!(
        available() && std::env::args_os().len() == 2,
        "expected the installed Nautilus command"
    );
    let dir = destination(
        &std::env::var("NAUTILUS_SCRIPT_CURRENT_URI")?,
        &std::env::current_dir()?,
    )?;
    let data = oink_foundation::paths::data_dir();
    anyhow::ensure!(crate::instance::is_running(&data) == Some(true), "Oink is not running");
    crate::ipc::Client::connect(&data)?.paste_as_file(dir)
}

pub(crate) fn paste(node: &crate::node::Node, dir: &Path) -> anyhow::Result<()> {
    let settings = node.settings();
    anyhow::ensure!(
        available() && node.native_services_enabled() && settings.paste_as_file,
        "disabled"
    );
    anyhow::ensure!(oink_linux::lock::locked() == Some(false), "session unavailable");
    anyhow::ensure!(dir.is_absolute() && dir.canonicalize()? == dir, "invalid destination");
    // Pin the selected directory while clipboard conversion may block. Only
    // the existing save routine chooses names and creates files exclusively.
    let folder = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_PATH)
        .open(dir)?;
    use std::os::fd::AsRawFd;
    let pinned = PathBuf::from(format!("/proc/self/fd/{}", folder.as_raw_fd()));
    anyhow::ensure!(pinned.canonicalize()? == dir, "destination changed");
    save(&pinned, &settings)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_is_opt_in_and_preserves_user_scripts() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("scripts").join(NAME);
        register(&path, false).unwrap();
        assert!(!path.parent().unwrap().exists());
        register(&path, true).unwrap();
        register(&path, true).unwrap();
        assert_eq!(fs::read(&path).unwrap(), SCRIPT);
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        register(&path, false).unwrap();
        assert!(!path.exists());
        fs::write(&path, "user script").unwrap();
        assert!(register(&path, true).is_err());
        register(&path, false).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "user script");
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(register(&link, true).is_err());
        register(&link, false).unwrap();
        assert!(link.is_symlink());
    }

    #[test]
    fn only_current_local_directory_is_accepted() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("a b#c");
        fs::create_dir(&cwd).unwrap();
        let cwd = cwd.canonicalize().unwrap();
        let uri = format!("file://{}/a%20b%23c", cwd.parent().unwrap().display());
        assert_eq!(destination(&uri, &cwd).unwrap(), cwd);
        assert!(destination(&uri, root.path()).is_err());
        for invalid in [
            "",
            "smb://host/share",
            "file://host/tmp",
            "file:///tmp/%zz",
            "file:///tmp/%",
        ] {
            assert!(destination(invalid, &cwd).is_err());
        }
    }
}
