use std::io::{self, Read, Write};

use super::{execution::execution_receipt, headers::validate_headers, metadata::{parent_block, receipt, synthetic_context}, rpc::{read_response, Rpc, MAX_RESPONSE_BYTES}, validation::ForkResult};
use crate::web::json::Json;

fn native_log(topics: Json) -> Json {
    Json::obj([
        ("address", Json::from(format!("0x{}", "11".repeat(20)))),
        ("topics", topics),
        ("data", Json::from("0x")),
    ])
}

fn native_event(logs: Json) -> Json {
    Json::obj([
        ("success", Json::Bool(true)),
        ("gas_used", Json::from(21_000u64)),
        ("logs", logs),
        ("created_address", Json::Null),
    ])
}

#[test]
fn p3_native_receipt_requires_arrays_and_log_fields() {
    let valid = native_event(Json::Arr(vec![native_log(Json::Arr(vec![Json::from("0x1")]))]));
    let actual = execution_receipt(&valid).unwrap();
    let topic = &actual.get("logs").unwrap().items().unwrap()[0].get("topics").unwrap().items().unwrap()[0];
    assert_eq!(topic.as_str(), Some(format!("0x{:0>64}", "1").as_str()));

    let missing_logs = Json::obj([("success", Json::Bool(true)), ("gas_used", Json::from(1u64)), ("created_address", Json::Null)]);
    assert!(execution_receipt(&missing_logs).is_err());
    for invalid in [Json::Null, Json::Bool(false), Json::from("logs"), Json::obj([] as [(&str, Json); 0])] {
        assert!(execution_receipt(&native_event(invalid)).is_err());
    }
    let missing_topics = Json::obj([("address", Json::from(format!("0x{}", "11".repeat(20)))), ("data", Json::from("0x"))]);
    assert!(execution_receipt(&native_event(Json::Arr(vec![missing_topics]))).is_err());
    for invalid in [Json::Null, Json::Bool(false), Json::from("topics"), Json::obj([] as [(&str, Json); 0])] {
        assert!(execution_receipt(&native_event(Json::Arr(vec![native_log(invalid)]))).is_err());
    }
    assert!(execution_receipt(&native_event(Json::Arr(vec![Json::Null]))).is_err());
    assert!(execution_receipt(&native_event(Json::Arr(vec![native_log(Json::Arr(vec![Json::from("0x1"); 5]))]))).is_err());
    assert!(execution_receipt(&native_event(Json::Arr(vec![native_log(Json::Arr(vec![Json::from("0xG")]))]))).is_err());
    let without_created = Json::obj([("success", Json::Bool(true)), ("gas_used", Json::from(1u64)), ("logs", Json::Arr(vec![]))]);
    assert!(execution_receipt(&without_created).is_err());
    assert!(execution_receipt(&native_event(Json::Arr(vec![]))).is_ok());
}

#[test]
fn failed_execution_does_not_report_diagnostic_logs_as_committed() {
    let mut failed = native_event(Json::Arr(vec![native_log(Json::Arr(vec![Json::from("0x1")]))]));
    failed.set("success", Json::Bool(false));
    let receipt = execution_receipt(&failed).unwrap();
    assert_eq!(receipt.get("status").and_then(Json::as_u64), Some(0));
    assert!(receipt.get("logs").unwrap().items().unwrap().is_empty());
    failed.set("logs", Json::Arr(vec![native_log(Json::Null)]));
    assert!(execution_receipt(&failed).is_err());
    failed.set("logs", Json::Arr(vec![]));
    failed.set("created_address", Json::from(format!("0x{}", "11".repeat(20))));
    assert!(execution_receipt(&failed).is_err());
}

#[test]
fn p3_rpc_receipt_rejects_missing_or_wrong_logs() {
    let hash = format!("0x{}", "22".repeat(32));
    let addr = format!("0x{}", "11".repeat(20));
    let identity = Json::obj([("transaction_hash", Json::from(hash.clone())), ("block_hash", Json::from(hash.clone())), ("block_number", Json::from(1u64)), ("transaction_index", Json::from(0u64))]);
    let request = Json::obj([("tx_type", Json::from(0u64)), ("caller", Json::from(addr.clone())), ("to", Json::from(addr.clone())), ("gas_limit", Json::from(21_000u64))]);
    let make = |log_value: Option<Json>| {
        let mut value = Json::obj([
            ("transactionHash", Json::from(hash.clone())), ("blockHash", Json::from(hash.clone())), ("blockNumber", Json::from("0x1")), ("transactionIndex", Json::from("0x0")),
            ("type", Json::from("0x0")), ("from", Json::from(addr.clone())), ("to", Json::from(addr.clone())),
            ("status", Json::from("0x1")), ("gasUsed", Json::from("0x5208")), ("cumulativeGasUsed", Json::from("0x5208")), ("contractAddress", Json::Null),
        ]);
        if let Some(logs) = log_value { value.set("logs", logs); }
        value
    };
    assert!(receipt(&make(None), &identity, &request, 0, 0).is_err());
    assert!(receipt(&make(Some(Json::Null)), &identity, &request, 0, 0).is_err());
    assert!(receipt(&make(Some(Json::Arr(vec![native_log(Json::Null)]))), &identity, &request, 0, 0).is_err());
    assert!(receipt(&make(Some(Json::Arr(vec![]))), &identity, &request, 0, 0).is_ok());
}

struct ChunkedReader { remaining: u64 }
impl Read for ChunkedReader {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let count = output.len().min(997).min(self.remaining as usize);
        output[..count].fill(b'x');
        self.remaining -= count as u64;
        Ok(count)
    }
}

#[test]
fn p3_metadata_response_limit_applies_across_chunks() {
    assert_eq!(read_response(ChunkedReader { remaining: MAX_RESPONSE_BYTES }).unwrap().len() as u64, MAX_RESPONSE_BYTES);
    assert!(read_response(ChunkedReader { remaining: MAX_RESPONSE_BYTES + 1 }).unwrap_err().0.contains("size limit"));
}

/// One local HTTP/1.1 chunked response, on an OS-selected port. The server stops
/// writing when the client closes after detecting an oversized body.
fn chunked_rpc(payload: Vec<u8>) -> (String, std::thread::JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let task = std::thread::spawn(move || {
        use std::io::BufRead;
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        stream.set_write_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        let mut request = std::io::BufReader::new(stream.try_clone().unwrap());
        let mut content_length = 0usize;
        loop {
            let mut line = String::new();
            if request.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" { break; }
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    content_length = value.trim().parse().unwrap();
                }
            }
        }
        assert!(content_length <= 4096, "fixture request must remain bounded");
        let mut body = vec![0; content_length];
        request.read_exact(&mut body).unwrap();
        if stream.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n").is_err() { return; }
        for part in payload.chunks(8192) {
            if write!(stream, "{:x}\r\n", part.len()).is_err()
                || stream.write_all(part).is_err()
                || stream.write_all(b"\r\n").is_err() { return; }
        }
        let _ = stream.write_all(b"0\r\n\r\n");
    });
    (format!("http://{address}/fixture"), task)
}

#[test]
fn p3_metadata_http_chunked_is_bounded_and_identity_checked() {
    use super::rpc::MetadataRpc;
    let (endpoint, task) = chunked_rpc(br#"{"jsonrpc":"2.0","id":1,"result":"0x1"}"#.to_vec());
    let result = MetadataRpc::new(&endpoint).unwrap().call("eth_chainId", Json::Arr(vec![])).unwrap();
    assert_eq!(result.as_str(), Some("0x1"));
    task.join().unwrap();

    let (endpoint, task) = chunked_rpc(br#"{"jsonrpc":"2.0","id":2,"result":"0x1"}"#.to_vec());
    let error = MetadataRpc::new(&endpoint).unwrap().call("eth_chainId", Json::Arr(vec![])).unwrap_err().0;
    assert!(error.contains("identity"));
    assert!(!error.contains(&endpoint));
    task.join().unwrap();

    let (endpoint, task) = chunked_rpc(vec![b'x'; MAX_RESPONSE_BYTES as usize + 1]);
    let error = MetadataRpc::new(&endpoint).unwrap().call("eth_chainId", Json::Arr(vec![])).unwrap_err().0;
    assert!(error.contains("size limit"), "{error}");
    assert!(!error.contains(&endpoint));
    task.join().unwrap();
}

fn context(number: u64, timestamp: u64, excess: u64) -> Json {
    Json::obj([("number", Json::from(number)), ("timestamp", Json::from(timestamp)), ("gas_limit", Json::from(100u64)), ("base_fee", Json::from("0x8")), ("excess_blob_gas", Json::from(excess))])
}

#[test]
fn p3_synthetic_context_checks_u64_boundaries() {
    let valid_time = 1_710_338_135;
    assert!(synthetic_context(&context(u64::MAX, valid_time, 0), 50, 0).is_err());
    assert!(synthetic_context(&context(1, u64::MAX, 0), 50, 0).is_err());
    assert!(synthetic_context(&context(1, valid_time, u64::MAX), 50, 393_217).is_err());
    let result = synthetic_context(&context(u64::MAX - 1, valid_time, u64::MAX), 50, 393_216).unwrap();
    assert_eq!(result.get("number").and_then(Json::as_u64), Some(u64::MAX));
    assert_eq!(result.get("excess_blob_gas").and_then(Json::as_u64), Some(u64::MAX));
}

struct ParentRpc(Json);
impl Rpc for ParentRpc {
    fn call(&mut self, _: &str, _: Json) -> ForkResult<Json> { Ok(self.0.clone()) }
}

#[test]
fn p3_ancestry_rejects_wrapped_block_number() {
    let hash = format!("0x{}", "33".repeat(32));
    let parent = Json::obj([("number", Json::from("0xffffffffffffffff")), ("hash", Json::from(hash.clone()))]);
    let child = Json::obj([("number", Json::from("0x0")), ("hash", Json::from(hash.clone())), ("parentHash", Json::from(hash.clone()))]);
    assert!(parent_block(&mut ParentRpc(parent), &child).is_err());
    let retained_parent = Json::obj([("number", Json::from(u64::MAX)), ("hash", Json::from(hash.clone())), ("parent_hash", Json::from(hash.clone())), ("timestamp", Json::from(1u64))]);
    let retained_target = Json::obj([("number", Json::from(0u64)), ("hash", Json::from(hash.clone())), ("parent_hash", Json::from(hash.clone())), ("timestamp", Json::from(2u64)), ("context", Json::Null), ("gas_used", Json::from(0u64)), ("blob_gas_used", Json::from(0u64)), ("beacon_root", Json::from(hash)), ("transaction_count", Json::from(0u64))]);
    assert!(validate_headers(&Json::obj([("parent_header", retained_parent), ("target_header", retained_target)])).is_err());
}
