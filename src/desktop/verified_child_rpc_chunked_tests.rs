use super::*;

fn response(headers: &str, body: &[u8]) -> Vec<u8> {
    let mut result = format!("HTTP/1.1 200 OK\r\n{headers}\r\n").into_bytes();
    result.extend_from_slice(body);
    result
}

#[test]
fn accepts_complete_chunked_json_with_mixed_hex_and_case() {
    let body = br#"{"jsonrpc":"2.0","id":1,"result":true}"#;
    let mut encoded = Vec::new();
    for part in body.chunks(11) {
        encoded.extend_from_slice(format!("{:X}\r\n", part.len()).as_bytes());
        encoded.extend_from_slice(part);
        encoded.extend_from_slice(b"\r\n");
    }
    encoded.extend_from_slice(b"0\r\n\r\n");
    let response = response("tRaNsFeR-EnCoDiNg: ChUnKeD\r\n", &encoded);
    assert_eq!(parse_response(&response).unwrap(), json!(true));
    for end in 0..response.len() {
        assert!(parse_response(&response[..end]).is_err(), "accepted truncated response at {end}");
    }
}

#[test]
fn chunked_framing_does_not_bypass_response_identity() {
    for body in [
        &br#"{"jsonrpc":"2.0","id":2,"result":true}"#[..],
        &br#"{"jsonrpc":"2.0","id":2,"id":1,"result":true}"#[..],
        &br#"{"jsonrpc":"2.0","id":1,"id":1,"result":true}"#[..],
        &br#"{"jsonrpc":"2.0","id":1,"result":[{"key":1,"key":2}]}"#[..],
        &br#"{"jsonrpc":"2.0","id":1,"error":null,"result":true}"#[..],
        &br#"{"jsonrpc":"2.0","id":1}"#[..],
    ] {
        let mut encoded = format!("{:x}\r\n", body.len()).into_bytes();
        encoded.extend_from_slice(body);
        encoded.extend_from_slice(b"\r\n0\r\n\r\n");
        assert!(parse_response(&response("Transfer-Encoding: chunked\r\n", &encoded)).is_err());
    }
}

#[test]
fn rejects_ambiguous_or_invalid_headers() {
    let end = b"0\r\n\r\n";
    for headers in [
        "Transfer-Encoding: chunked\r\nContent-Length: 0\r\n",
        "Content-Length: 0\r\nTransfer-Encoding: chunked\r\n",
        "Transfer-Encoding: chunked\r\ntransfer-encoding: chunked\r\n",
        "Transfer-Encoding: gzip, chunked\r\n",
        "Transfer-Encoding : chunked\r\n",
        "Transfer-Encoding: chunked\r\nTrailer: X-Test\r\n",
        "Transfer-Encoding: chunked\r\nX-Test: one\r\nx-test: two\r\n",
        "Content-Length: +0\r\n",
        "Content-Length: 0, 0\r\n",
        "X-Test: value\r\n folded: value\r\n",
    ] {
        assert!(parse_response(&response(headers, end)).is_err(), "accepted {headers:?}");
    }
    assert!(parse_response(b"HTTP/1.0 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n").is_err());
}

#[test]
fn rejects_chunk_extensions_trailers_bad_delimiters_and_extra_bytes() {
    for encoded in [
        &b"1;ext=x\r\na\r\n0\r\n\r\n"[..],
        &b"+1\r\na\r\n0\r\n\r\n"[..],
        &b" 1\r\na\r\n0\r\n\r\n"[..],
        &b"g\r\na\r\n0\r\n\r\n"[..],
        &b"1\r\naX\n0\r\n\r\n"[..],
        &b"1\r\na\r\n0\r\nX-Test: value\r\n\r\n"[..],
        &b"0\r\n\r\nextra"[..],
        &b"00000000000000000\r\n\r\n"[..],
    ] {
        assert!(decode_chunked(encoded).is_err(), "accepted {encoded:?}");
    }
}

#[test]
fn enforces_chunk_count_and_declared_body_limits() {
    let mut encoded = Vec::new();
    for _ in 0..MAX_CHUNKS { encoded.extend_from_slice(b"1\r\nx\r\n"); }
    let mut valid = encoded.clone();
    valid.extend_from_slice(b"0\r\n\r\n");
    assert_eq!(decode_chunked(&valid).unwrap().len(), MAX_CHUNKS);
    encoded.extend_from_slice(b"1\r\nx\r\n0\r\n\r\n");
    assert!(decode_chunked(&encoded).is_err());
    let oversized = format!("{:x}\r\n", MAX_BODY + 1);
    assert!(decode_chunked(oversized.as_bytes()).is_err());
    assert!(decode_chunked(b"ffffffffffffffff\r\n").is_err());
}

#[test]
fn enforces_header_and_encoded_response_limits() {
    let mut oversized_header = b"HTTP/1.1 200 OK\r\nX-Test: ".to_vec();
    oversized_header.extend(std::iter::repeat(b'a').take(MAX_HEADER));
    oversized_header.extend_from_slice(b"\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n");
    assert!(parse_response(&oversized_header).is_err());
    assert!(parse_response(&vec![b'x'; MAX_RESPONSE + 1]).is_err());
}
