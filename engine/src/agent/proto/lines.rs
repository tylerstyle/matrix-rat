//! Reading and writing lines and bytes on a connection, with a limit to their length and to the
//! time the other side may take.

use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::Instant;

/// What [`LineReader::next`] found.
#[derive(PartialEq, Eq)]
pub enum Read {
    Line(String),
    /// The other side closed (what it had begun of a line is dropped).
    Eof,
    /// The line is longer than allowed: where the next one starts is unknown, so the
    /// connection is of no more use.
    TooLong,
    /// A line that is not UTF-8.
    Invalid,
    /// Nothing came for as long as the caller waits between lines.
    Idle,
    /// A line was begun and not finished in time.
    Stalled,
}

/// Hand-written: a line is a request or an answer, with rooms and texts in it.
impl std::fmt::Debug for Read {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Line(line) => write!(f, "Line({} bytes)", line.len()),
            Self::Eof => f.write_str("Eof"),
            Self::TooLong => f.write_str("TooLong"),
            Self::Invalid => f.write_str("Invalid"),
            Self::Idle => f.write_str("Idle"),
            Self::Stalled => f.write_str("Stalled"),
        }
    }
}

/// Reads lines of a bounded length from `reader`, keeping at most that length (and one
/// read) in memory. [`next`](Self::next) may be dropped at any await and called again.
pub struct LineReader<R> {
    reader: R,
    buffer: Vec<u8>,
    /// How far the buffer has been searched for the end of the line.
    searched: usize,
    max: usize,
    /// When the line being read began to arrive.
    began: Option<Instant>,
}

impl<R: AsyncRead + Unpin> LineReader<R> {
    pub fn new(reader: R, max: usize) -> Self {
        Self {
            reader,
            buffer: Vec::new(),
            searched: 0,
            max,
            began: None,
        }
    }

    /// The next line, without its end. `idle`: how long to wait for a line to begin
    /// (`None`: for ever). `whole`: how long a line may take from its first byte to
    /// its end (`None`: as long as it likes).
    pub async fn next(
        &mut self,
        idle: Option<Duration>,
        whole: Option<Duration>,
    ) -> std::io::Result<Read> {
        loop {
            if let Some(at) = self.buffer[self.searched..]
                .iter()
                .position(|byte| *byte == b'\n')
            {
                let end = self.searched + at;
                let mut line: Vec<u8> = self.buffer.drain(..=end).collect();
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                self.searched = 0;
                // What is left is the start of the next line, which begins now.
                self.began = (!self.buffer.is_empty()).then(Instant::now);
                if line.len() > self.max {
                    return Ok(Read::TooLong);
                }
                return Ok(match String::from_utf8(line) {
                    Ok(line) => Read::Line(line),
                    Err(_) => Read::Invalid,
                });
            }
            self.searched = self.buffer.len();
            if self.buffer.len() > self.max {
                return Ok(Read::TooLong);
            }
            let limit = match self.began {
                Some(began) => whole.map(|whole| whole.saturating_sub(began.elapsed())),
                None => idle,
            };
            let mut chunk = [0u8; 4096];
            let read = match limit {
                Some(limit) => {
                    match tokio::time::timeout(limit, self.reader.read(&mut chunk)).await {
                        Ok(read) => read?,
                        Err(_) if self.began.is_some() => return Ok(Read::Stalled),
                        Err(_) => return Ok(Read::Idle),
                    }
                }
                None => self.reader.read(&mut chunk).await?,
            };
            if read == 0 {
                return Ok(Read::Eof);
            }
            if self.began.is_none() {
                self.began = Some(Instant::now());
            }
            self.buffer.extend_from_slice(&chunk[..read]);
        }
    }

    /// Exactly `count` bytes that are not a line: those of a file, which follow the
    /// line that says how many there are. `stall`: how long to wait for more of them
    /// each time. An end before the last of them, or a stall, is an error: half a file
    /// is none. (Not to be dropped half-way: what was read by then is gone, and the
    /// connection of no more use.)
    pub async fn bytes(&mut self, count: usize, stall: Duration) -> std::io::Result<Vec<u8>> {
        let there = self.buffer.len().min(count);
        let mut bytes: Vec<u8> = self.buffer.drain(..there).collect();
        self.searched = 0;
        self.began = (!self.buffer.is_empty()).then(Instant::now);
        // As it comes, not `count` at once: that is only what the other side says.
        let mut chunk = vec![0u8; 64 * 1024];
        while bytes.len() < count {
            let most = chunk.len().min(count - bytes.len());
            let read = tokio::time::timeout(stall, self.reader.read(&mut chunk[..most]))
                .await
                .map_err(|_| std::io::Error::from(std::io::ErrorKind::TimedOut))??;
            if read == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            bytes.extend_from_slice(&chunk[..read]);
        }
        Ok(bytes)
    }

    /// Waits until the other side does anything: sends a byte (which stays to be read,
    /// as part of a line or not), closes, or breaks off. For when it has nothing to say.
    /// May be dropped at any time.
    pub async fn stirs(&mut self) {
        if !self.buffer.is_empty() {
            return;
        }
        let mut chunk = [0u8; 64];
        if let Ok(read @ 1..) = self.reader.read(&mut chunk).await {
            self.began = Some(Instant::now());
            self.buffer.extend_from_slice(&chunk[..read]);
        }
    }

    /// Whether the other side has [stirred](Self::stirs) already, as far as that is
    /// known without waiting.
    pub async fn has_stirred(&mut self) -> bool {
        tokio::time::timeout(Duration::ZERO, self.stirs())
            .await
            .is_ok()
    }

    /// Bytes held that are not a whole line yet.
    #[cfg(test)]
    pub fn held(&self) -> usize {
        self.buffer.len()
    }
}

/// Writes `line` and its end, giving up after `limit`: a reader that does not read
/// must not hold the writer for ever.
pub async fn write_line<W: AsyncWrite + Unpin>(
    writer: &mut W,
    line: &str,
    limit: Duration,
) -> std::io::Result<()> {
    let mut bytes = Vec::with_capacity(line.len() + 1);
    bytes.extend_from_slice(line.as_bytes());
    bytes.push(b'\n');
    let write = async {
        writer.write_all(&bytes).await?;
        writer.flush().await
    };
    match tokio::time::timeout(limit, write).await {
        Ok(result) => result,
        Err(_) => Err(std::io::ErrorKind::TimedOut.into()),
    }
}

/// Writes the bytes of a file, in pieces, giving up when one of them is not taken for
/// `stall`.
pub async fn write_bytes<W: AsyncWrite + Unpin>(
    writer: &mut W,
    bytes: &[u8],
    stall: Duration,
) -> std::io::Result<()> {
    for piece in bytes.chunks(64 * 1024) {
        match tokio::time::timeout(stall, writer.write_all(piece)).await {
            Ok(wrote) => wrote?,
            Err(_) => return Err(std::io::ErrorKind::TimedOut.into()),
        }
    }
    match tokio::time::timeout(stall, writer.flush()).await {
        Ok(flushed) => flushed,
        Err(_) => Err(std::io::ErrorKind::TimedOut.into()),
    }
}

#[cfg(test)]
mod tests;
