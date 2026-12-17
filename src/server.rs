use std::io::{self, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};

/// Bind the listener and preserve the OS error kind for callers.
pub fn bind(address: &str) -> io::Result<TcpListener> {
    TcpListener::bind(address)
        .map_err(|error| io::Error::new(error.kind(), format!("failed to bind {address}: {error}")))
}

/// Serve one connection at a time until the listener fails or the input ends.
pub fn serve(incoming: impl Iterator<Item = io::Result<TcpStream>>) -> io::Result<()> {
    for connection in incoming {
        let mut stream = match connection {
            Ok(stream) => stream,
            Err(error) => match error.kind() {
                // A peer can disappear while its connection is still queued.
                ErrorKind::Interrupted
                | ErrorKind::ConnectionAborted
                | ErrorKind::ConnectionReset => continue,
                _ => return Err(error),
            },
        };

        if let Err(error) = echo(&mut stream) {
            eprintln!("Client error: {error}");
        }
    }
    Ok(())
}

fn echo(stream: &mut TcpStream) -> io::Result<()> {
    let mut buffer = [0; 4096];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(count) => stream.write_all(&buffer[..count])?,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}
