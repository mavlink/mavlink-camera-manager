//! `startSession` dedupe per consumer: a retried `startSession` whose
//! predecessor never negotiated must replace it (otherwise half-negotiated
//! sessions pile up, e.g. in the 502 retry loop), but a consumer opening
//! another stream while its first one is still negotiating must keep both.
//!
//! The clients here never answer an offer, like a client stuck in a retry loop.

use super::*;
use crate::common::api::start_webrtc_session_as;

/// How long after the last live session the stream must go back to Idle
/// (5 s grace + watcher tick), still well under the 30 s FailSafeKiller.
const IDLE_BY: Duration = Duration::from_secs(10);

/// A client reconnects with the same consumer id and retries `startSession`.
/// The abandoned session must be dropped: once the retry's own connection
/// ends, nothing may keep the stream awake.
#[tokio::test]
async fn test_retried_start_session_replaces_unanswered_one() {
    let (mcm, client) = setup_fake_rtsp("dedupe_retry", "dedupe_retry").await;
    let (first, _first_sink, _first_stream) =
        start_webrtc_session(&mcm.signalling_url()).await.unwrap();
    tokio::time::sleep(Duration::from_secs(4)).await;

    let retry = start_webrtc_session_as(&mcm.signalling_url(), Some(first.consumer_id))
        .await
        .unwrap();
    drop(retry);

    client
        .wait_for_stream_state(StreamStatusState::Idle, IDLE_BY)
        .await
        .expect("abandoned session was not replaced by the retry");
}

/// The same consumer starting a second stream while its first is still
/// negotiating must not lose the first.
#[tokio::test]
async fn test_second_start_session_keeps_negotiating_one() {
    let (mcm, client) = setup_fake_rtsp("dedupe_young", "dedupe_young").await;
    let (first, _first_sink, _first_stream) =
        start_webrtc_session(&mcm.signalling_url()).await.unwrap();

    let second = start_webrtc_session_as(&mcm.signalling_url(), Some(first.consumer_id))
        .await
        .unwrap();
    drop(second);

    tokio::time::sleep(IDLE_BY).await;
    assert_eq!(
        client.list_streams().await.unwrap()[0].state,
        StreamStatusState::Running,
        "negotiating session was dropped by a second stream of the same consumer"
    );
}
