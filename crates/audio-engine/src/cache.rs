use std::{
    collections::HashSet,
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use reqwest::{
    StatusCode, Url,
    blocking::Client,
    header::{CONTENT_RANGE, RANGE},
};
use symphonia::core::io::MediaSource;

const BLOCK_SIZE: u64 = 256 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// Each block is fetched at most once successfully and read back from the temporary file.
/// Holes in the file represent ranges that have not been requested yet.
pub(crate) struct DiskCache {
    client: Client,
    url: Url,
    file: File,
    length: u64,
    position: u64,
    cached: HashSet<u64>,
    cancelled: Arc<AtomicBool>,
}

impl DiskCache {
    pub(crate) fn open(url: Url, cancelled: Arc<AtomicBool>) -> io::Result<Self> {
        let mut cache = Self {
            client: Client::builder()
                .no_proxy()
                .timeout(REQUEST_TIMEOUT)
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(io::Error::other)?,
            url,
            file: tempfile::tempfile()?,
            length: 0,
            position: 0,
            cached: HashSet::new(),
            cancelled,
        };
        cache.fetch(0)?;
        Ok(cache)
    }

    fn fetch(&mut self, start: u64) -> io::Result<()> {
        let mut end = start.saturating_add(BLOCK_SIZE - 1);
        if self.length != 0 {
            end = end.min(self.length - 1);
        }

        // Retry a dropped or timed-out transfer at the same offset. A partial write is
        // never marked as cached, so the retry overwrites it from the beginning.
        match self.fetch_once(start, end) {
            Err(error) if error.kind() == io::ErrorKind::ConnectionAborted => {
                self.fetch_once(start, end)
            }
            result => result,
        }
    }

    fn fetch_once(&mut self, start: u64, end: u64) -> io::Result<()> {
        self.check_cancelled()?;
        let mut request = self.client.get(self.url.clone());
        if self.url.host_str() == Some("127.0.0.1")
            && self.url.path().starts_with("/api/remote/listen/")
        {
            request = request.header("x-libremusic", "desktop");
        }
        let mut response = request
            .header(RANGE, format!("bytes={start}-{end}"))
            .send()
            .map_err(transfer_error)?;
        if response.status() != StatusCode::PARTIAL_CONTENT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("expected HTTP 206, received {}", response.status()),
            ));
        }
        let (actual_start, actual_end, length) = response
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(parse_content_range)
            .filter(|&(_, _, length)| length != 0)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid Content-Range"))?;
        let expected_end = end.min(length - 1);
        if actual_start != start
            || start > expected_end
            || actual_end != expected_end
            || (self.length != 0 && self.length != length)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "mismatched HTTP byte range",
            ));
        }
        let count = expected_end - start + 1;
        if response.content_length() != Some(count) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "mismatched Content-Length",
            ));
        }

        self.file.seek(SeekFrom::Start(start))?;
        let mut remaining = count;
        let mut buffer = [0; 16 * 1024];
        while remaining > 0 {
            self.check_cancelled()?;
            let limit = remaining.min(buffer.len() as u64) as usize;
            let bytes = response
                .read(&mut buffer[..limit])
                .map_err(transfer_error)?;
            if bytes == 0 {
                return Err(transfer_error("incomplete HTTP byte range"));
            }
            self.file.write_all(&buffer[..bytes])?;
            remaining -= bytes as u64;
        }
        self.length = length;
        self.cached.insert(start);
        Ok(())
    }

    fn check_cancelled(&self) -> io::Result<()> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Err(io::Error::other("track stopped"));
        }
        Ok(())
    }
}

fn transfer_error(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionAborted, error)
}

fn parse_content_range(value: &str) -> Option<(u64, u64, u64)> {
    let (range, total) = value.strip_prefix("bytes ")?.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    Some((start.parse().ok()?, end.parse().ok()?, total.parse().ok()?))
}

impl Read for DiskCache {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.check_cancelled()?;
        if buffer.is_empty() || self.position >= self.length {
            return Ok(0);
        }
        let start = self.position / BLOCK_SIZE * BLOCK_SIZE;
        if !self.cached.contains(&start) {
            self.fetch(start)?;
        }
        let remaining = (BLOCK_SIZE - (self.position - start)).min(self.length - self.position);
        let limit = remaining.min(buffer.len() as u64) as usize;
        self.file.seek(SeekFrom::Start(self.position))?;
        let bytes = self.file.read(&mut buffer[..limit])?;
        if bytes == 0 {
            return Err(io::Error::other("cached range is missing from disk"));
        }
        self.position += bytes as u64;
        Ok(bytes)
    }
}

impl Seek for DiskCache {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let position = match from {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
            SeekFrom::End(offset) => self.length.checked_add_signed(offset),
        };
        self.position = position
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid cache seek"))?;
        Ok(self.position)
    }
}

impl MediaSource for DiskCache {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.length)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        net::{Ipv4Addr, TcpListener, TcpStream},
        thread::{self, JoinHandle},
    };

    #[derive(Clone, Copy)]
    pub(crate) enum Reply {
        Range,
        Full,
        WrongOffset,
        Truncated,
    }

    pub(crate) fn serve(data: Vec<u8>, replies: &[Reply]) -> (Url, JoinHandle<Vec<(u64, u64)>>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let url = Url::parse(&format!("http://{}/track", listener.local_addr().unwrap())).unwrap();
        let replies = replies.to_vec();
        let thread = thread::spawn(move || {
            replies
                .into_iter()
                .map(|reply| {
                    let (mut stream, _) = listener.accept().unwrap();
                    stream.set_read_timeout(Some(REQUEST_TIMEOUT)).unwrap();
                    stream.set_write_timeout(Some(REQUEST_TIMEOUT)).unwrap();
                    let range = requested_range(&stream);
                    let (start, requested_end) = range;
                    let end = requested_end.min(data.len() as u64 - 1);
                    let count = end - start + 1;
                    let reported_start = start + u64::from(matches!(reply, Reply::WrongOffset));
                    let status = if matches!(reply, Reply::Full) {
                        "200 OK"
                    } else {
                        "206 Partial Content"
                    };
                    write!(
                        stream,
                        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {count}\r\n\
                         Content-Range: bytes {reported_start}-{end}/{}\r\n\r\n",
                        data.len()
                    )
                    .unwrap();
                    match reply {
                        Reply::Range => stream
                            .write_all(&data[start as usize..=end as usize])
                            .unwrap(),
                        Reply::Truncated => stream.write_all(&[0; 8]).unwrap(),
                        Reply::Full | Reply::WrongOffset => {}
                    }
                    range
                })
                .collect()
        });
        (url, thread)
    }

    fn requested_range(stream: &TcpStream) -> (u64, u64) {
        let reader = BufReader::new(stream);
        reader
            .lines()
            .map(|line| line.unwrap())
            .take_while(|line| !line.is_empty())
            .find_map(|line| {
                let line = line.to_ascii_lowercase();
                let (start, end) = line.strip_prefix("range: bytes=")?.split_once('-')?;
                Some((start.parse().unwrap(), end.parse().unwrap()))
            })
            .unwrap()
    }

    fn open(url: Url) -> io::Result<DiskCache> {
        DiskCache::open(url, Arc::new(AtomicBool::new(false)))
    }

    #[test]
    fn caches_progressively_across_blocks_and_seeks_past_uncached_data() {
        let block = BLOCK_SIZE as usize;
        let data: Vec<u8> = (0..3 * block + 17)
            .map(|index| (index % 251) as u8)
            .collect();
        let (url, server) = serve(data.clone(), &[Reply::Range; 3]);
        let mut cache = open(url).unwrap();
        assert_eq!(cache.byte_len(), Some(data.len() as u64));
        assert_eq!(cache.cached, HashSet::from([0]));

        cache.seek(SeekFrom::Start(BLOCK_SIZE - 2)).unwrap();
        let mut crossing = [0; 4];
        cache.read_exact(&mut crossing).unwrap();
        assert_eq!(crossing, &data[block - 2..block + 2]);

        cache.seek(SeekFrom::End(-4)).unwrap();
        let mut tail = Vec::new();
        cache.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, &data[data.len() - 4..]);
        assert!(!cache.cached.contains(&(2 * BLOCK_SIZE)));
        assert_eq!(
            server.join().unwrap(),
            [
                (0, BLOCK_SIZE - 1),
                (BLOCK_SIZE, 2 * BLOCK_SIZE - 1),
                (3 * BLOCK_SIZE, data.len() as u64 - 1),
            ]
        );

        cache.seek(SeekFrom::Current(2)).unwrap();
        assert_eq!(cache.read(&mut crossing).unwrap(), 0);
        cache.seek(SeekFrom::Start(7)).unwrap();
        cache.read_exact(&mut crossing).unwrap();
        assert_eq!(crossing, &data[7..11]);
        assert!(cache.seek(SeekFrom::Current(-12)).is_err());
        assert_eq!(cache.stream_position().unwrap(), 11);
    }

    #[test]
    fn retries_a_truncated_response_and_reads_the_replacement() {
        let data = vec![77; 4096];
        let (url, server) = serve(data.clone(), &[Reply::Truncated, Reply::Range]);
        let mut cache = open(url).unwrap();
        let mut actual = Vec::new();
        cache.read_to_end(&mut actual).unwrap();
        assert_eq!(actual, data);
        assert_eq!(server.join().unwrap(), [(0, BLOCK_SIZE - 1); 2]);
    }

    #[test]
    fn rejects_full_responses_and_inconsistent_ranges() {
        for reply in [Reply::Full, Reply::WrongOffset] {
            let (url, server) = serve(vec![77; 32], &[reply]);
            assert!(matches!(open(url), Err(error) if error.kind() == io::ErrorKind::InvalidData));
            assert_eq!(server.join().unwrap(), [(0, BLOCK_SIZE - 1)]);
        }
    }
}
