//! Use the existing engine supervisor protocol. No process signals are sent
//! directly by Ghidra Hand, and a queued command is not evidence of recovery.
use crate::engine::EngineError;
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions},
};
use std::{
    io::{Read, Write},
    path::Path,
    sync::Arc,
};

#[derive(Clone)]
pub struct Supervisor(Arc<Dir>);

#[derive(Clone, Copy)]
pub(crate) enum Command {
    Restart,
    Stop,
    Start,
    Heap(u32),
}

fn unavailable() -> EngineError {
    EngineError::Rejected("Native worker supervisor unavailable".into())
}

impl Supervisor {
    pub fn new(path: &Path) -> Result<Self, EngineError> {
        if !path.is_absolute() {
            return Err(EngineError::Configuration);
        }
        let dir = Dir::open_ambient_dir(path, ambient_authority()).map_err(|_| unavailable())?;
        #[cfg(unix)]
        {
            use cap_std::fs::FileTypeExt;
            if !dir
                .symlink_metadata("worker-control.fifo")
                .map_err(|_| unavailable())?
                .file_type()
                .is_fifo()
            {
                return Err(unavailable());
            }
        }
        Ok(Self(Arc::new(dir)))
    }

    pub(crate) fn directory(&self) -> Result<Dir, EngineError> {
        self.0.try_clone().map_err(|_| unavailable())
    }

    fn scalar(&self, index: usize, suffix: &str) -> Result<Option<u32>, EngineError> {
        let path = format!("workers/worker-{index}.{suffix}");
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
        }
        let file = match self.0.open_with(&path, &options) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(unavailable()),
        };
        if !file.metadata().map_err(|_| unavailable())?.is_file() {
            return Err(unavailable());
        }
        let mut value = String::new();
        file.take(64)
            .read_to_string(&mut value)
            .map_err(|_| unavailable())?;
        let value = value
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|v| *v > 0)
            .ok_or_else(unavailable)?;
        Ok(Some(value))
    }
    pub(crate) fn pid(&self, index: usize) -> Result<Option<u32>, EngineError> {
        self.scalar(index, "pid")
    }
    pub(crate) fn heap(&self, index: usize) -> Result<Option<u32>, EngineError> {
        self.scalar(index, "heap-mb")
    }
    pub(crate) fn stopped(&self, index: usize) -> Result<bool, EngineError> {
        match self
            .0
            .symlink_metadata(format!("workers/worker-{index}.stopped"))
        {
            Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => Ok(true),
            Ok(_) => Err(unavailable()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(_) => Err(unavailable()),
        }
    }

    pub(crate) fn send(&self, index: usize, command: Command) -> Result<(), EngineError> {
        #[cfg(unix)]
        {
            use cap_std::fs::FileTypeExt;
            use cap_std::fs::OpenOptionsExt;
            let mut options = OpenOptions::new();
            options
                .write(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
            let mut file = self
                .0
                .open_with("worker-control.fifo", &options)
                .map_err(|_| unavailable())?;
            if !file
                .metadata()
                .map_err(|_| unavailable())?
                .file_type()
                .is_fifo()
            {
                return Err(unavailable());
            }
            let text = match command {
                Command::Restart => format!("restart {index}\n"),
                Command::Stop => format!("stop {index}\n"),
                Command::Start => format!("start {index}\n"),
                Command::Heap(value) => format!("heap {index} {value}\n"),
            };
            // One bounded write (well below PIPE_BUF), never replay a partial command.
            if file
                .write(text.as_bytes())
                .map_err(|_| EngineError::OutcomeUnknown)?
                != text.len()
            {
                return Err(EngineError::OutcomeUnknown);
            }
            Ok(())
        }
        #[cfg(not(unix))]
        {
            let _ = (index, command);
            Err(unavailable())
        }
    }
}
