use super::OwnedNode;

#[test]
fn p1_ephemeral_capability_rejects_zero_and_invalid_handles() {
    assert!(OwnedNode::from_ephemeral_child_handle(0, 0).is_err());
    assert!(OwnedNode::from_ephemeral_child_handle(0, 34567).is_err());
}
