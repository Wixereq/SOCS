use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::Path,
};

const DESKTOP_FILE: &str = "applications/io.socs.app.desktop";
const OLD_DESKTOP_FILE: &str = "applications/io.socs.desktop.desktop";
const ICON_FILE: &str = "icons/hicolor/128x128/apps/io.socs.desktop.user-launcher.png";
const ICON: &[u8] = include_bytes!("../icons/tray.png");
const MANAGED: &str = "X-SOCS-Managed=true";

fn managed_entry(path: &Path) -> Result<Option<bool>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_file() {
        return Ok(Some(false));
    }
    let content = fs::read(path)?;
    Ok(Some(
        content
            .split(|byte| *byte == b'\n')
            .any(|line| line == MANAGED.as_bytes()),
    ))
}

pub fn installed(data: &Path) -> Result<bool> {
    Ok(managed_entry(&data.join(DESKTOP_FILE))? == Some(true))
}

/// The program a menu launcher should start. Inside an AppImage the running executable lives
/// in a temporary mount, so point at the AppImage file itself instead.
pub fn executable() -> Result<std::path::PathBuf> {
    match std::env::var_os("APPIMAGE") {
        Some(appimage) if Path::new(&appimage).is_absolute() => Ok(appimage.into()),
        _ => Ok(std::env::current_exe()?),
    }
}

pub fn migrate(data: &Path, executable: &Path) -> Result<()> {
    let old_entry = data.join(OLD_DESKTOP_FILE);
    if managed_entry(&old_entry)? == Some(true) && set_installed(data, executable, true)? {
        remove_file(&old_entry)?;
    }
    Ok(())
}

pub fn set_installed(data: &Path, executable: &Path, enabled: bool) -> Result<bool> {
    let entry = data.join(DESKTOP_FILE);
    let icon = data.join(ICON_FILE);
    match (enabled, managed_entry(&entry)?) {
        (true, Some(true)) => return Ok(true),
        (false, None | Some(false)) => return Ok(false),
        (true, Some(false)) => {
            anyhow::bail!("An existing SOCS application menu entry is managed outside the app")
        }
        (false, Some(true)) => {
            remove_file(&entry)?;
            if matches!(fs::read(&icon), Ok(bytes) if bytes == ICON) {
                remove_file(&icon)?;
            }
            return Ok(false);
        }
        (true, None) => {}
    }

    let content = desktop_entry(executable)?;
    match write_new_file(&icon, ICON) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists && fs::read(&icon)? == ICON => {}
        Err(error) => return Err(error).context("Could not install the SOCS launcher icon"),
    }
    match write_new_file(&entry, content.as_bytes()) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == ErrorKind::AlreadyExists && installed(data)? => Ok(true),
        Err(error) => Err(error).context("Could not install the SOCS application menu entry"),
    }
}

fn desktop_entry(executable: &Path) -> Result<String> {
    let executable = executable
        .to_str()
        .context("The launcher requires a UTF-8 executable path")?;
    ensure!(
        !executable.chars().any(char::is_control),
        "The executable path contains a control character"
    );
    // The desktop file value and the Exec argument each have their own escaping.
    let argument = executable
        .replace('\\', r"\\\\")
        .replace('"', r#"\\""#)
        .replace('$', r"\\$")
        .replace('\x60', "\\\\\x60")
        .replace('%', "%%");
    let command = if executable.contains('=') {
        // env treats arguments containing '=' as assignments, even after '--'.
        r#"/bin/sh -c "exec \\"\\$0\\"""#
    } else {
        "env --"
    };
    Ok(format!(
        "[Desktop Entry]\nType=Application\nName=SOCS\nExec={command} \"{argument}\"\n\
         Icon=io.socs.desktop.user-launcher\nTerminal=false\nCategories=AudioVideo;Video;Recorder;\n{MANAGED}\n"
    ))
}

fn write_new_file(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().expect("launcher path has a parent");
    fs::create_dir_all(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(contents)?;
    temporary
        .persist_noclobber(path)
        .map_err(|error| error.error)?;
    Ok(())
}

fn remove_file(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_and_removes_only_the_managed_launcher() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let data = directory.path();
        let executable = Path::new("/tmp/SOCS 100%/socs-desktop");
        let entry = data.join(DESKTOP_FILE);
        assert!(!installed(data)?);
        assert!(set_installed(data, executable, true)?);
        assert!(set_installed(data, executable, true)?);
        assert!(installed(data)?);
        assert!(
            fs::read_to_string(&entry)?.contains("Exec=env -- \"/tmp/SOCS 100%%/socs-desktop\"")
        );
        assert_eq!(fs::read(data.join(ICON_FILE))?, ICON);

        assert!(!set_installed(data, executable, false)?);
        assert!(!entry.exists());
        assert!(!data.join(ICON_FILE).exists());

        let packaged_entry = "[Desktop Entry]\nName=Packaged SOCS\n";
        fs::write(&entry, packaged_entry)?;
        assert!(set_installed(data, executable, true).is_err());
        assert!(!set_installed(data, executable, false)?);
        assert_eq!(fs::read_to_string(entry)?, packaged_entry);
        Ok(())
    }

    #[test]
    fn migrates_the_previous_managed_launcher() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let data = directory.path();
        let old_entry = data.join(OLD_DESKTOP_FILE);
        fs::create_dir_all(old_entry.parent().unwrap())?;
        fs::write(&old_entry, format!("[Desktop Entry]\n{MANAGED}\n"))?;
        migrate(data, Path::new("/tmp/socs-desktop"))?;
        assert!(installed(data)?);
        assert!(!old_entry.exists());
        Ok(())
    }
}
