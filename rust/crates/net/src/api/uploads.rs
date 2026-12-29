//! Attachments staged for one message.

use crate::error::Error;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const MIB: u64 = 1024 * 1024;
pub const MAX_FILE: u64 = 20 * MIB;
pub const MAX_TOTAL: u64 = 24 * MIB;
pub const MAX_FILES: usize = 10;

/// A recorded Ogg Opus memo.
#[derive(Clone, Debug)]
pub struct VoiceMemo {
    pub seconds: f64,
    /// Raw waveform samples; sent base64 encoded.
    pub waveform: Vec<u8>,
}

#[derive(Clone)]
enum Source {
    /// Only metadata is held; the file is read, and checked for changes, on send.
    File {
        path: PathBuf,
        modified: SystemTime,
    },
    Bytes(Vec<u8>),
}

#[derive(Clone)]
pub struct Upload {
    name: String,
    pub description: String,
    pub spoiler: bool,
    size: u64,
    source: Source,
    pub(crate) memo: Option<VoiceMemo>,
}

impl std::fmt::Debug for Upload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Upload")
            .field("size", &self.size)
            .field("spoiler", &self.spoiler)
            .finish_non_exhaustive()
    }
}

const CHANGED: Error = Error::Invalid("An attachment changed. Remove it and select it again.");

impl Upload {
    fn new(name: String, size: u64, source: Source) -> Self {
        Self {
            name,
            description: String::new(),
            spoiler: false,
            size,
            source,
            memo: None,
        }
    }

    /// A file on disk. Blocks briefly on the metadata read.
    pub fn file(path: impl AsRef<Path>) -> Result<Self, Error> {
        const UNFIT: Error = Error::Invalid("Choose a nonempty file up to 20 MiB.");
        let path = std::path::absolute(path.as_ref()).map_err(|_| UNFIT)?;
        let meta = std::fs::metadata(&path).map_err(|_| UNFIT)?;
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_FILE {
            return Err(UNFIT);
        }
        let name = path
            .file_name()
            .ok_or(UNFIT)?
            .to_string_lossy()
            .into_owned();
        let modified = meta.modified().map_err(|_| UNFIT)?;
        Ok(Self::new(name, meta.len(), Source::File { path, modified }))
    }

    /// In-memory content, e.g. a clipboard PNG named `clipboard.png`.
    pub fn bytes(name: impl Into<String>, data: Vec<u8>) -> Result<Self, Error> {
        if data.is_empty() || data.len() as u64 > MAX_FILE {
            return Err(Error::Invalid("Clipboard image exceeds the upload limit."));
        }
        Ok(Self::new(
            name.into(),
            data.len() as u64,
            Source::Bytes(data),
        ))
    }

    pub fn voice_memo(ogg: Vec<u8>, memo: VoiceMemo) -> Result<Self, Error> {
        if ogg.is_empty()
            || ogg.len() as u64 > MAX_FILE
            || !memo.seconds.is_finite()
            || memo.seconds < 0.0
        {
            return Err(Error::Invalid("The voice memo exceeds the upload limit."));
        }
        let mut upload = Self::new(
            "voice-message.ogg".into(),
            ogg.len() as u64,
            Source::Bytes(ogg),
        );
        upload.memo = Some(memo);
        Ok(upload)
    }

    /// The name Discord receives, including the spoiler prefix.
    pub fn name(&self) -> String {
        if self.spoiler {
            format!("SPOILER_{}", self.name)
        } else {
            self.name.clone()
        }
    }

    pub fn rename(&mut self, name: impl Into<String>) {
        self.name = name.into();
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn is_voice_memo(&self) -> bool {
        self.memo.is_some()
    }

    pub(crate) fn validate(files: &[Self]) -> Result<(), Error> {
        if files.len() > MAX_FILES || files.iter().map(|f| f.size).sum::<u64>() > MAX_TOTAL {
            return Err(Error::Invalid(
                "A message can include up to 10 files and 24 MiB in total.",
            ));
        }
        Ok(())
    }

    /// Reads the content off the async threads.
    pub(crate) async fn read(&self) -> Result<Vec<u8>, Error> {
        let (path, modified) = match &self.source {
            Source::Bytes(data) => return Ok(data.clone()),
            Source::File { path, modified } => (path.clone(), *modified),
        };
        let size = self.size;
        tokio::task::spawn_blocking(move || read_unchanged(&path, size, modified))
            .await
            .map_err(|_| CHANGED)?
    }
}

fn read_unchanged(path: &Path, size: u64, modified: SystemTime) -> Result<Vec<u8>, Error> {
    use std::io::Read as _;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        options.share_mode(1); // FILE_SHARE_READ: no writers while we read.
    }
    let file = options.open(path).map_err(|_| CHANGED)?;
    let meta = file.metadata().map_err(|_| CHANGED)?;
    if meta.len() != size || meta.modified().map_err(|_| CHANGED)? != modified {
        return Err(CHANGED);
    }
    let mut data = Vec::new();
    file.take(size + 1)
        .read_to_end(&mut data)
        .map_err(|_| CHANGED)?;
    if data.len() as u64 != size {
        return Err(CHANGED);
    }
    Ok(data)
}
