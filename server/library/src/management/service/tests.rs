use super::*;

/// A preview's token signs the expiry its row reads back, even when
/// rounding to the millisecond crosses a second.
#[test]
fn a_token_signs_the_expiry_the_row_reads_back() {
    for at in [1_760_086_400.999_7, 1_760_086_400.123_456, 1_760_086_400.0] {
        let stored = crate::clock::secs(crate::clock::ms(at));
        assert_eq!(token_expiry(at), token_expiry(stored), "{at}");
    }
}

/// A read an album needs during apply that finds the database busy
/// sends the job back to the queue; only another failure leaves the
/// album alone as failed.
#[test]
fn a_busy_read_during_apply_never_fails_the_album() {
    let busy = Refused::unread(ManagementError::Busy("busy".to_owned()), "a", "album state");
    assert!(matches!(busy, Refused::Busy(ManagementError::Busy(_))));
    let broken = Refused::unread(
        ManagementError::Store("gone".to_owned()),
        "a",
        "album state",
    );
    assert!(matches!(broken, Refused::Reason(reason) if reason.code == "WRITE_FAILED"));
}
