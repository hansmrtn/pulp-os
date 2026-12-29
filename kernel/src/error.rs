// unified error type for pulp-os
//
// single Copy type carrying ErrorKind (what) and a &'static str
// source tag (where); smol-epub boundary converts via From impls

use core::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorKind {
    // storage / sd card
    NoCard,
    OpenVolume,
    OpenDir,
    OpenFile,
    ReadFailed,
    WriteFailed,
    SeekFailed,
    DeleteFailed,
    DirFull,
    NotFound,

    // data / parsing
    ParseFailed,
    InvalidData,
    BadEncoding,

    // resources
    OutOfMemory,
    BufferTooSmall,

    // network (upload)
    NetworkIo,
    Protocol,

    // catch-all
    Other,
}

impl ErrorKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoCard => "no sd card",
            Self::OpenVolume => "open volume failed",
            Self::OpenDir => "open dir failed",
            Self::OpenFile => "open file failed",
            Self::ReadFailed => "read failed",
            Self::WriteFailed => "write failed",
            Self::SeekFailed => "seek failed",
            Self::DeleteFailed => "delete failed",
            Self::DirFull => "directory full",
            Self::NotFound => "not found",
            Self::ParseFailed => "parse failed",
            Self::InvalidData => "invalid data",
            Self::BadEncoding => "bad encoding",
            Self::OutOfMemory => "out of memory",
            Self::BufferTooSmall => "buffer too small",
            Self::NetworkIo => "network error",
            Self::Protocol => "protocol error",
            Self::Other => "error",
        }
    }
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

// one discriminant byte + one &'static str pointer; cheap to copy
// source is module_path!() or a short caller-supplied tag
#[derive(Clone, Copy)]
pub struct Error {
    kind: ErrorKind,
    source: &'static str,
}

impl Error {
    #[inline]
    pub const fn new(kind: ErrorKind, source: &'static str) -> Self {
        Self { kind, source }
    }

    #[inline]
    pub const fn kind(&self) -> ErrorKind {
        self.kind
    }

    #[inline]
    pub const fn with_source(self, source: &'static str) -> Self {
        Self {
            kind: self.kind,
            source,
        }
    }

    #[inline]
    pub const fn as_str(&self) -> &'static str {
        self.kind.as_str()
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.source.is_empty() {
            write!(f, "Error({:?})", self.kind)
        } else {
            write!(f, "Error({:?} @ {:?})", self.kind, self.source)
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.source.is_empty() {
            f.write_str(self.kind.as_str())
        } else {
            write!(f, "{} [{}]", self.kind.as_str(), self.source)
        }
    }
}

// equality is semantic: kind only, source is diagnostic
impl PartialEq for Error {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.kind == other.kind
    }
}

impl Eq for Error {}

// Map &'static str error strings from smol-epub into typed ErrorKind.
//
// smol-epub (and the upload module) return &'static str errors across
// the crate boundary. Each known string is matched to an ErrorKind;
// unrecognised strings fall through to ErrorKind::Other silently.
impl From<&'static str> for Error {
    #[inline]
    fn from(msg: &'static str) -> Self {
        let kind = match msg {
            "read error" | "read error during upload" => ErrorKind::NetworkIo,
            "no sd card" => ErrorKind::NoCard,
            "write failed" => ErrorKind::WriteFailed,
            "bad OPF path" | "bad encoding" | "filename encoding error" => ErrorKind::BadEncoding,
            "boundary too long"
            | "part headers too large"
            | "invalid filename"
            | "upload incomplete"
            | "connection closed during headers" => ErrorKind::Protocol,
            _ if msg.contains("OOM")
                || msg.contains("out of memory")
                || msg.contains("too large for memory")
                || msg.contains("CD too large") =>
            {
                ErrorKind::OutOfMemory
            }
            _ if msg.contains("read failed") || msg.contains("read local header failed") => {
                ErrorKind::ReadFailed
            }
            _ if msg.contains("not found")
                || msg.contains("no .opf")
                || msg.contains("no filename") =>
            {
                ErrorKind::NotFound
            }
            _ if msg.contains("too small")
                || msg.contains("truncated")
                || msg.contains("invalid")
                || msg.contains("bad ")
                || msg.contains("mismatch") =>
            {
                ErrorKind::InvalidData
            }
            _ if msg.contains("parse failed") || msg.contains("no title") => ErrorKind::ParseFailed,
            _ => ErrorKind::Other,
        };
        Self { kind, source: msg }
    }
}

// project back to &'static str for the smol-epub trait boundary
impl From<Error> for &'static str {
    #[inline]
    fn from(e: Error) -> &'static str {
        if e.source.is_empty() {
            e.kind.as_str()
        } else {
            e.source
        }
    }
}

pub type Result<T> = core::result::Result<T, Error>;
