use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{fs, io::Write, path::{Path, PathBuf}};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    #[default]
    Monitor,
    Window,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Codec {
    #[default]
    H264,
    Hevc,
    Av1,
}

impl Codec {
    pub fn prefix(self) -> &'static str {
        match self { Self::H264 => "h264", Self::Hevc => "hevc", Self::Av1 => "av1" }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncoderChoice {
    pub name: String,
    pub adapter: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub source: Source,
    pub capture_target: Option<String>,
    pub audio: bool,
    /// Record all desktop audio during window capture instead of only that application.
    pub desktop_audio: bool,
    pub microphone: bool,
    pub codec: Codec,
    pub encoder: Option<EncoderChoice>,
    pub max_height: u32,
    pub fps: u32,
    pub bitrate_mbps: u32,
    pub replay_seconds: u32,
    pub replay_mib: u32,
    pub clips: PathBuf,
    pub dark: bool,
    pub seed_color: String,
    /// Replay shortcut on Windows; Linux binds it through the desktop portal.
    pub shortcut: String,
}

impl Default for Settings {
    fn default() -> Self {
        let clips = directories::UserDirs::new()
            .map(|dirs| dirs.video_dir().unwrap_or_else(|| dirs.home_dir()).join("SOCS"))
            .unwrap_or_else(|| std::env::temp_dir().join("SOCS"));
        Self {
            source: Source::Monitor, capture_target: None, audio: true, desktop_audio: false, microphone: false, codec: Codec::H264,
            encoder: None, max_height: 1080, fps: 60, bitrate_mbps: 12, replay_seconds: 30,
            replay_mib: 256, clips, dark: true, seed_color: "#b3a5ff".into(),
            shortcut: crate::hotkey::DEFAULT_SHORTCUT.into(),
        }
    }
}

impl Settings {
    /// Where playback audio comes from: the whole desktop for monitors, or when desktop audio is on.
    pub fn playback_source(&self) -> Source {
        if self.desktop_audio { Source::Monitor } else { self.source }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!((144..=4320).contains(&self.max_height), "Height must be between 144 and 4320");
        ensure!((1..=144).contains(&self.fps), "Frame rate must be between 1 and 144");
        ensure!((1..=200).contains(&self.bitrate_mbps), "Bitrate must be between 1 and 200 Mbps");
        ensure!((2..=900).contains(&self.replay_seconds), "Replay must be between 2 and 900 seconds");
        ensure!((8..=2048).contains(&self.replay_mib), "Replay budget must be between 8 and 2048 MiB");
        ensure!(self.clips.is_absolute(), "Clip directory must be an absolute path");
        ensure!(self.seed_color.as_bytes().first() == Some(&b'#')
            && self.seed_color.len() == 7
            && self.seed_color.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit),
            "Seed color must be a six-digit hex color");
        crate::hotkey::parse(&self.shortcut)?;
        Ok(())
    }

    pub fn load() -> Result<Self> {
        let settings: Self = read_json(&config_dir()?.join("settings.json"))?.unwrap_or_default();
        settings.validate()?;
        Ok(settings)
    }

    pub fn store(&self) -> Result<()> {
        self.validate()?;
        write_json(&config_dir()?.join("settings.json"), self)
    }
}

pub(crate) fn project_dirs() -> Result<directories::ProjectDirs> {
    directories::ProjectDirs::from("io", "SOCS", "SOCS").context("No local application directory")
}

pub(crate) fn config_dir() -> Result<PathBuf> {
    Ok(project_dirs()?.config_dir().to_owned())
}

pub(crate) fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::File::open(path) {
        Ok(file) => Ok(Some(serde_json::from_reader(file).with_context(|| path.display().to_string())?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let dir = path.parent().context("Missing settings directory")?;
    fs::create_dir_all(dir)?;
    let mut temporary = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer_pretty(&mut temporary, value)?;
    temporary.write_all(b"\n")?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_audio_takes_playback_from_the_whole_desktop() {
        let mut settings = Settings { source: Source::Window, ..Settings::default() };
        assert_eq!(settings.playback_source(), Source::Window);
        settings.desktop_audio = true;
        assert_eq!(settings.playback_source(), Source::Monitor);
        settings.source = Source::Monitor;
        settings.desktop_audio = false;
        assert_eq!(settings.playback_source(), Source::Monitor);
    }
}
