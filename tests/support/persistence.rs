use ferrumdb::protocol::{Frame, IncrementalDecoder, encode};
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

pub const LIMIT: Duration = Duration::from_secs(8);

pub struct Scratch(pub PathBuf);
impl Scratch {
    pub fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        fs::create_dir_all("target").unwrap();
        loop {
            let path = PathBuf::from(format!(
                "target/aof-integration-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("{e}"),
            }
        }
    }

    pub fn journal(&self) -> PathBuf {
        self.0.join("restart.aof")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub struct Client {
    socket: BufReader<TcpStream>,
    decoder: IncrementalDecoder,
}
impl Client {
    pub fn connect(address: SocketAddr) -> Self {
        let socket = TcpStream::connect_timeout(&address, LIMIT).unwrap();
        socket.set_read_timeout(Some(LIMIT)).unwrap();
        socket.set_write_timeout(Some(LIMIT)).unwrap();
        socket.set_nodelay(true).unwrap();
        Self {
            socket: BufReader::new(socket),
            decoder: IncrementalDecoder::new(),
        }
    }

    pub fn call(&mut self, args: &[&[u8]]) -> Frame {
        let request = Frame::Array(args.iter().map(|bytes| bulk(bytes)).collect());
        let mut wire = Vec::new();
        encode(&request, &mut wire).unwrap();
        self.socket.get_mut().write_all(&wire).unwrap();
        loop {
            let bytes = self.socket.fill_buf().unwrap();
            assert!(!bytes.is_empty(), "connection closed before response");
            let (used, frame) = self.decoder.feed(bytes).unwrap();
            self.socket.consume(used);
            if let Some(frame) = frame {
                return frame;
            }
        }
    }

    pub fn ok(&mut self, args: &[&[u8]]) {
        assert_eq!(
            self.call(args),
            Frame::SimpleString("OK".into()),
            "{args:?}"
        );
    }

    pub fn int(&mut self, args: &[&[u8]], expected: i64) {
        assert_eq!(self.call(args), Frame::Integer(expected), "{args:?}");
    }

    pub fn info(&mut self, section: &[u8]) -> String {
        let Frame::BulkString(text) = self.call(&[b"INFO", section]) else {
            panic!("expected INFO")
        };
        String::from_utf8(text).unwrap()
    }
}

pub fn bulk(bytes: &[u8]) -> Frame {
    Frame::BulkString(bytes.to_vec())
}

pub fn metric(text: &str, name: &str) -> u64 {
    text.lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(field, _)| *field == name)
        .unwrap_or_else(|| panic!("missing {name} in {text}"))
        .1
        .parse()
        .unwrap()
}
