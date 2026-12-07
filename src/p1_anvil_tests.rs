use super::*;

#[test]
fn p1_selects_only_one_owned_ipv4_loopback_listener() {
    let owned = (42, [127, 0, 0, 1], 34567);
    assert_eq!(select_ephemeral_listener(42, &[], &[]).unwrap(), None);
    assert_eq!(select_ephemeral_listener(42, &[owned], &[]).unwrap(), Some(34567));
    assert_eq!(select_ephemeral_listener(42, &[owned, (43, [127, 0, 0, 1], 34568)], &[]).unwrap(), Some(34567));
    assert!(select_ephemeral_listener(0, &[owned], &[]).is_err());
    assert!(select_ephemeral_listener(42, &[owned, (42, [127, 0, 0, 1], 34568)], &[]).is_err());
    assert!(select_ephemeral_listener(42, &[(42, [0, 0, 0, 0], 34567)], &[]).is_err());
    assert!(select_ephemeral_listener(42, &[(42, [127, 0, 0, 1], 0)], &[]).is_err());
    assert!(select_ephemeral_listener(42, &[owned], &[(42, 34568)]).is_err());
}

#[test]
fn p1_rejects_other_listeners_that_could_share_the_port() {
    let owned = (42, [127, 0, 0, 1], 34567);
    assert!(select_ephemeral_listener(42, &[owned, (43, [127, 0, 0, 1], 34567)], &[]).is_err());
    assert!(select_ephemeral_listener(42, &[owned, (43, [0, 0, 0, 0], 34567)], &[]).is_err());
    assert!(select_ephemeral_listener(42, &[owned], &[(43, 34567)]).is_err());
}

#[test]
fn p1_port_zero_is_explicit_and_restarts_as_zero() {
    let mut node = AnvilNode::new_silent(0);
    let args = |node: &AnvilNode| node.base_command().get_args().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>();
    assert_eq!(args(&node), ["--port", "0", "--host", "127.0.0.1", "--steps-tracing"]);
    node.port = 34567;
    node.stop().unwrap();
    assert_eq!(node.port(), 0);
    assert_eq!(args(&node)[..2], ["--port", "0"]);
    assert_eq!(args(&AnvilNode::new(8545)), ["--port", "8545"]);
}

#[cfg(not(windows))]
#[test]
fn p1_unix_ephemeral_start_fails_before_spawning() {
    let mut node = AnvilNode::new_silent(0);
    assert!(node.start().is_err());
    assert!(node.process.is_none());
    assert_eq!(node.port(), 0);
}

#[cfg(windows)]
#[test]
fn p1_invalid_process_handle_cannot_discover_a_port() {
    assert!(owned_ephemeral_listener(std::ptr::null_mut()).is_err());
}

#[cfg(windows)]
#[test]
fn p1_listener_table_parser_rejects_truncation() {
    assert!(listener_rows::<u32>(&[]).is_err());
    assert!(listener_rows::<u32>(&1u32.to_ne_bytes()).is_err());
    let mut bytes = 1u32.to_ne_bytes().to_vec();
    bytes.extend_from_slice(&123u32.to_ne_bytes());
    assert_eq!(listener_rows::<u32>(&bytes).unwrap(), vec![123]);
}
