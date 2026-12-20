use std::io::{self, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};

use crate::command;
use crate::protocol::{Frame, IncrementalDecoder, encode};
use crate::runtime::Runtime;
use crate::storage::Store;

/// Bind the listener and preserve the OS error kind for callers.
pub fn bind(address: &str) -> io::Result<TcpListener> {
    TcpListener::bind(address)
        .map_err(|error| io::Error::new(error.kind(), format!("failed to bind {address}: {error}")))
}

/// Serve one connection at a time until the listener fails or the input ends.
pub fn serve(incoming: impl Iterator<Item = io::Result<TcpStream>>) -> io::Result<()> {
    // One database per server invocation, shared by successive connections.
    let mut store = Store::new();
    let mut runtime = Runtime::new();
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

        runtime.accepted(stream.local_addr().ok().map(|address| address.port()));
        if let Err(error) = handle_connection(&mut stream, &mut store, &mut runtime) {
            eprintln!("Client error: {error}");
        }
    }
    Ok(())
}

fn handle_connection(
    stream: &mut TcpStream,
    store: &mut Store,
    runtime: &mut Runtime,
) -> io::Result<()> {
    let mut decoder = IncrementalDecoder::new();
    let mut input = [0; 4096];
    let mut output = Vec::new();

    loop {
        let count = match stream.read(&mut input) {
            Ok(0) => {
                if decoder.finish().is_err() {
                    runtime.protocol_error();
                    // A peer that half-closed its write side can still read errors.
                    reply(
                        stream,
                        &mut output,
                        Frame::Error("ERR truncated request".into()),
                    )?;
                }
                return Ok(());
            }
            Ok(count) => count,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };

        // A read may end inside a frame or contain several pipelined requests.
        let mut remaining = &input[..count];
        while !remaining.is_empty() {
            let (used, request) = match decoder.feed(remaining) {
                Ok(result) => result,
                // There is no reliable next frame boundary after a framing error.
                Err(_) => {
                    runtime.protocol_error();
                    return reply(
                        stream,
                        &mut output,
                        Frame::Error("ERR protocol error".into()),
                    );
                }
            };
            if used == 0 || used > remaining.len() {
                return Err(io::Error::other("invalid decoder progress"));
            }
            remaining = &remaining[used..];
            if let Some(request) = request {
                // A write failure ends this connection but cannot undo a completed command.
                // INFO sees previously completed requests. Count this one
                // exactly once, even if its reply never reaches the peer.
                let response = command::execute_with_runtime(request, store, Some(runtime));
                runtime.completed(matches!(response, Frame::Error(_)));
                reply(stream, &mut output, response)?;
            }
        }
    }
}

fn reply(stream: &mut TcpStream, output: &mut Vec<u8>, response: Frame) -> io::Result<()> {
    output.clear();
    encode(&response, output)?;
    drop(response);
    stream.write_all(output)
}
