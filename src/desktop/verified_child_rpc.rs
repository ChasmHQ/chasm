//! A separate, non-pooled child RPC transport. Replay remains disabled until every
//! consumer (including debugger handoff) uses an equally constrained transport.

use super::OwnedNode;
use serde_json::{json, Value};
use std::{net::{Ipv4Addr, SocketAddr, SocketAddrV4}, sync::{atomic::Ordering, Arc}, time::Duration};
use tokio::{io::AsyncReadExt, net::TcpStream, time::timeout};

const MAX_REQUEST: usize = 1024 * 1024;
const MAX_HEADER: usize = 16 * 1024;
const MAX_BODY: usize = 16 * 1024 * 1024;
const MAX_CHUNKS: usize = 4096;
const MAX_CHUNK_SIZE_DIGITS: usize = 16;
// Each chunk has at most 16 hex digits, two CRLFs, plus the final chunk.
const MAX_RESPONSE: usize = MAX_HEADER + MAX_BODY + (MAX_CHUNKS + 1) * (MAX_CHUNK_SIZE_DIGITS + 4);
const DEADLINE: Duration = Duration::from_secs(30);
const RECEIVER_DEADLINE: Duration = Duration::from_millis(500);
const RECEIVER_RETRY: Duration = Duration::from_millis(10);

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SubmissionStatus {
    NotSubmitted,
    OutcomeUnknown,
    ResponseVerified,
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SubmissionPhase {
    Ready,
    WriteStarted,
    Finished(SubmissionStatus),
}

// A future caller must mark the attempt before any write and accept a response under the revocation gate.
// ResponseVerified means the envelope was verified, not that the RPC operation succeeded.
#[allow(dead_code)]
struct SubmissionState {
    phase: SubmissionPhase,
}

#[allow(dead_code)]
impl SubmissionState {
    fn new() -> Self {
        Self { phase: SubmissionPhase::Ready }
    }

    fn begin_write(&mut self) -> bool {
        if self.phase != SubmissionPhase::Ready {
            return false;
        }
        self.phase = SubmissionPhase::WriteStarted;
        true
    }

    fn accept_verified_response(&mut self) -> bool {
        if self.phase != SubmissionPhase::WriteStarted {
            return false;
        }
        self.phase = SubmissionPhase::Finished(SubmissionStatus::ResponseVerified);
        true
    }

    fn interrupt(&mut self) -> SubmissionStatus {
        let status = match self.phase {
            SubmissionPhase::Ready => SubmissionStatus::NotSubmitted,
            SubmissionPhase::WriteStarted => SubmissionStatus::OutcomeUnknown,
            SubmissionPhase::Finished(status) => status,
        };
        self.phase = SubmissionPhase::Finished(status);
        status
    }
}

fn is_read_only_method(method: &str) -> bool {
    matches!(method,
        "eth_chainId" | "eth_blockNumber" | "eth_getBlockByNumber" | "eth_getBlockByHash"
        | "eth_getTransactionByHash" | "eth_getTransactionReceipt" | "eth_getCode"
        | "eth_getBalance" | "eth_getStorageAt" | "eth_getTransactionCount" | "eth_call"
        | "debug_traceCall" | "debug_traceTransaction" | "web3_clientVersion")
}

#[allow(dead_code)]
pub(in crate::desktop) struct VerifiedChildRpc {
    node: Arc<OwnedNode>,
}

#[allow(dead_code)]
impl VerifiedChildRpc {
    pub(in crate::desktop) fn new(node: Arc<OwnedNode>) -> Self { Self { node } }

    pub(in crate::desktop) async fn call(&self, method: &str, params: Value) -> Result<Value, &'static str> {
        timeout(DEADLINE, self.call_inner(method, params)).await.map_err(|_| "Child RPC deadline exceeded.")?
    }

    async fn call_inner(&self, method: &str, params: Value) -> Result<Value, &'static str> {
        if !cfg!(windows) { return Err("Child RPC verification is unsupported on this platform."); }
        if !is_read_only_method(method) { return Err("Child RPC method is not read-only."); }
        let body = serde_json::to_vec(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
            .map_err(|_| "Invalid child RPC request.")?;
        if body.len() > MAX_REQUEST { return Err("Child RPC request too large."); }
        if !self.node.ephemeral || self.node.port == 0 || !self.node.active.load(Ordering::Acquire) {
            return Err("Child RPC capability unavailable.");
        }
        let remote = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, self.node.port));
        let mut stream = TcpStream::connect(remote).await.map_err(|_| "Child RPC connection failed.")?;
        let local = stream.local_addr().map_err(|_| "Child RPC socket inspection failed.")?;
        if stream.peer_addr().map_err(|_| "Child RPC socket inspection failed.")? != remote {
            return Err("Child RPC receiver could not be verified.");
        }
        // Windows may publish the accepted socket after connect returns. Retry the
        // kernel attribution briefly, without sending application bytes meanwhile.
        let until = tokio::time::Instant::now() + RECEIVER_DEADLINE;
        loop {
            if !self.node.active.load(Ordering::Acquire) {
                return Err("Child RPC capability unavailable.");
            }
            if verify_receiver(&self.node, local, remote) { break; }
            if tokio::time::Instant::now() >= until {
                return Err("Child RPC receiver could not be verified.");
            }
            tokio::time::sleep(RECEIVER_RETRY).await;
        }
        if !self.node.active.load(Ordering::Acquire) {
            return Err("Child RPC capability unavailable.");
        }
        // This is the verified socket itself; it is never handed to a connection pool.
        let header = format!("POST / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", self.node.port, body.len());
        write_verified(&self.node, &stream, header.as_bytes()).await?;
        write_verified(&self.node, &stream, &body).await?;
        let mut response = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let n = stream.read(&mut chunk).await.map_err(|error| {
                #[cfg(test)]
                eprintln!("verified child RPC read error in {:?}: {:?} after {} response bytes (client port {})", std::thread::current().name(), error.kind(), response.len(), local.port());
                #[cfg(not(test))]
                let _ = error;
                "Child RPC read failed."
            })?;
            if n == 0 { break; }
            if response.len().checked_add(n).filter(|n| *n <= MAX_RESPONSE).is_none() {
                return Err("Child RPC response too large.");
            }
            response.extend_from_slice(&chunk[..n]);
        }
        let result = parse_response(&response)?;
        // A response accepted under the gate precedes revocation; a revoked
        // capability cannot accept a late in-flight response.
        with_active_write(&self.node, || result)
    }
}

fn with_active_write<T>(node: &OwnedNode, operation: impl FnOnce() -> T) -> Result<T, &'static str> {
    let _guard = node.write_gate.lock().map_err(|_| "Child RPC capability unavailable.")?;
    if !node.active.load(Ordering::Acquire) { return Err("Child RPC capability unavailable."); }
    Ok(operation())
}

async fn write_verified(node: &OwnedNode, stream: &TcpStream, mut bytes: &[u8]) -> Result<(), &'static str> {
    while !bytes.is_empty() {
        stream.writable().await.map_err(|_| "Child RPC write failed.")?;
        let result = with_active_write(node, || stream.try_write(bytes))?;
        match result {
            Ok(0) => return Err("Child RPC write failed."),
            Ok(count) => bytes = &bytes[count..],
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(_) => return Err("Child RPC write failed."),
        }
    }
    Ok(())
}

fn header_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~')
}

fn decode_chunked(mut input: &[u8]) -> Result<Vec<u8>, &'static str> {
    let mut body = Vec::new();
    let mut chunks = 0usize;
    loop {
        let end = input.windows(2).position(|w| w == b"\r\n").ok_or("Invalid child RPC chunk.")?;
        let size_bytes = &input[..end];
        if size_bytes.is_empty() || size_bytes.len() > MAX_CHUNK_SIZE_DIGITS {
            return Err("Invalid child RPC chunk size.");
        }
        let mut size = 0usize;
        for &byte in size_bytes {
            let digit = match byte {
                b'0'..=b'9' => byte - b'0',
                b'a'..=b'f' => byte - b'a' + 10,
                b'A'..=b'F' => byte - b'A' + 10,
                _ => return Err("Invalid child RPC chunk size."),
            };
            size = size.checked_mul(16).and_then(|n| n.checked_add(digit as usize))
                .ok_or("Invalid child RPC chunk size.")?;
        }
        input = &input[end + 2..];
        if size == 0 {
            // No trailers or trailing bytes, including a second message, are accepted.
            if input != b"\r\n" { return Err("Invalid child RPC chunk trailer."); }
            return Ok(body);
        }
        chunks += 1;
        if chunks > MAX_CHUNKS || body.len().checked_add(size).filter(|n| *n <= MAX_BODY).is_none() {
            return Err("Child RPC chunked body too large.");
        }
        let after = size.checked_add(2).ok_or("Invalid child RPC chunk.")?;
        if input.len() < after || &input[size..after] != b"\r\n" {
            return Err("Invalid child RPC chunk.");
        }
        body.extend_from_slice(&input[..size]);
        input = &input[after..];
    }
}

fn parse_response(response: &[u8]) -> Result<Value, &'static str> {
    use std::{borrow::Cow, collections::HashSet};
    if response.len() > MAX_RESPONSE { return Err("Child RPC response too large."); }
    let end = response.windows(4).position(|w| w == b"\r\n\r\n").ok_or("Invalid child RPC response.")?;
    if end + 4 > MAX_HEADER { return Err("Child RPC headers too large."); }
    let headers = std::str::from_utf8(&response[..end]).map_err(|_| "Invalid child RPC response.")?;
    let mut lines = headers.split("\r\n");
    let status = lines.next();
    if !matches!(status, Some("HTTP/1.1 200 OK") | Some("HTTP/1.0 200 OK")) {
        return Err("Child RPC HTTP status rejected.");
    }
    let mut length = None;
    let mut chunked = false;
    let mut names = HashSet::new();
    for line in lines {
        let (name, value) = line.split_once(':').ok_or("Invalid child RPC headers.")?;
        if name.is_empty() || !name.bytes().all(header_name_byte)
            || !value.bytes().all(|byte| byte == b'\t' || (b' '..=b'~').contains(&byte))
            || !names.insert(name.to_ascii_lowercase())
        { return Err("Invalid child RPC headers."); }
        let value = value.trim_matches([' ', '\t']);
        if name.eq_ignore_ascii_case("trailer") { return Err("Child RPC trailers rejected."); }
        if name.eq_ignore_ascii_case("transfer-encoding") {
            if status != Some("HTTP/1.1 200 OK") || !value.eq_ignore_ascii_case("chunked") {
                return Err("Child RPC transfer encoding rejected.");
            }
            chunked = true;
        } else if name.eq_ignore_ascii_case("content-length") {
            if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err("Invalid child RPC headers.");
            }
            length = Some(value.parse::<usize>().map_err(|_| "Invalid child RPC headers.")?);
        }
    }
    if chunked && length.is_some() { return Err("Ambiguous child RPC body framing."); }
    let encoded = &response[end + 4..];
    let body: Cow<'_, [u8]> = if chunked {
        Cow::Owned(decode_chunked(encoded)?)
    } else {
        if encoded.len() > MAX_BODY || length != Some(encoded.len()) { return Err("Invalid child RPC body length."); }
        Cow::Borrowed(encoded)
    };
    let value: Value = serde_json::from_slice(&body).map_err(|_| "Invalid child RPC JSON.")?;
    if value.get("jsonrpc").and_then(Value::as_str) != Some("2.0") || value.get("id") != Some(&json!(1)) {
        return Err("Invalid child RPC envelope.");
    }
    if value.get("error").is_some() { return Err("Child RPC returned an error."); }
    value.get("result").cloned().ok_or("Invalid child RPC envelope.")
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy)]
struct ReceiverRow {
    local: SocketAddrV4,
    remote: SocketAddrV4,
    pid: u32,
    established: bool,
}

#[cfg(any(windows, test))]
fn receiver_matches(rows: &[ReceiverRow], pid: u32, client: SocketAddrV4, server: SocketAddrV4) -> bool {
    if pid == 0 || *client.ip() != Ipv4Addr::LOCALHOST || *server.ip() != Ipv4Addr::LOCALHOST
        || client.port() == 0 || server.port() == 0 { return false; }
    let mut matches = rows.iter().filter(|r| r.established && r.local == server && r.remote == client);
    matches.next().is_some_and(|row| row.pid == pid) && matches.next().is_none()
}

#[cfg(windows)]
fn verify_receiver(node: &OwnedNode, local: SocketAddr, remote: SocketAddr) -> bool {
    use windows_sys::Win32::{
        Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR, WAIT_TIMEOUT},
        NetworkManagement::IpHelper::{GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_CONNECTIONS},
        Networking::WinSock::AF_INET,
        System::Threading::{GetProcessId, WaitForSingleObject},
    };
    let (SocketAddr::V4(local), SocketAddr::V4(remote)) = (local, remote) else { return false; };
    let handle = node.handle as _;
    if unsafe { WaitForSingleObject(handle, 0) } != WAIT_TIMEOUT { return false; }
    let pid = unsafe { GetProcessId(handle) };
    let mut length = 0u32;
    let status = unsafe { GetExtendedTcpTable(std::ptr::null_mut(), &mut length, 0, AF_INET as u32, TCP_TABLE_OWNER_PID_CONNECTIONS, 0) };
    if status != ERROR_INSUFFICIENT_BUFFER || !(4..=16 * 1024 * 1024).contains(&length) { return false; }
    let mut bytes = vec![0u8; length as usize];
    let status = unsafe { GetExtendedTcpTable(bytes.as_mut_ptr().cast(), &mut length, 0, AF_INET as u32, TCP_TABLE_OWNER_PID_CONNECTIONS, 0) };
    if status != NO_ERROR || length < 4 || length as usize > bytes.len() { return false; }
    let count = u32::from_ne_bytes(bytes[..4].try_into().unwrap()) as usize;
    let size = std::mem::size_of::<MIB_TCPROW_OWNER_PID>();
    if count.checked_mul(size).and_then(|n| n.checked_add(4)).is_none_or(|n| n > length as usize) { return false; }
    let rows: Vec<_> = (0..count).map(|i| {
        let row = unsafe { std::ptr::read_unaligned(bytes.as_ptr().add(4 + i * size).cast::<MIB_TCPROW_OWNER_PID>()) };
        ReceiverRow {
            local: SocketAddrV4::new(Ipv4Addr::from(row.dwLocalAddr.to_ne_bytes()), u16::from_be(row.dwLocalPort as u16)),
            remote: SocketAddrV4::new(Ipv4Addr::from(row.dwRemoteAddr.to_ne_bytes()), u16::from_be(row.dwRemotePort as u16)),
            pid: row.dwOwningPid,
            established: row.dwState == 5, // MIB_TCP_STATE_ESTAB
        }
    }).collect();
    let matches = receiver_matches(&rows, pid, local, remote);
    matches && unsafe { WaitForSingleObject(handle, 0) } == WAIT_TIMEOUT && node.active.load(Ordering::Acquire)
}

#[cfg(not(windows))]
fn verify_receiver(_node: &OwnedNode, _local: SocketAddr, _remote: SocketAddr) -> bool { false }

#[cfg(test)]
#[path = "verified_child_rpc_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "verified_child_rpc_chunked_tests.rs"]
mod chunked_tests;
