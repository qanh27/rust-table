//! M1-02: the fake session passes the shared suite skeleton.

use rt_testutil::fake::FakeSession;
use rt_testutil::session_suite;

#[tokio::test(flavor = "multi_thread")]
async fn fake_passes_the_shared_suite() {
    session_suite::run_all(Box::new(FakeSession::default()), &FakeSession::SUITE_SQL).await;
}
