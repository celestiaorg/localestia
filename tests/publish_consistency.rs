mod utils;

use std::collections::BTreeMap;
use std::time::Duration;

use celestia_rpc::prelude::*;
use celestia_rpc::TxConfig;

use utils::{make_blob, make_namespace, setup};

/// A height must be complete when it becomes visible: blobs written, EDS built, header fixed.
/// Readers racing on a freshly published height must see exactly what later readers see.
/// Before the fix, the height was bumped before the blobs were written and the EDS and header
/// were built lazily on first read, so eager readers saw different header times (and
/// occasionally missing blobs or a different data root).
#[tokio::test]
async fn heights_are_published_complete_under_concurrent_submit_and_read() {
    let ctx = setup().await;
    let client = &ctx.client;
    let namespace = make_namespace(42);
    let start = client
        .header_network_head()
        .await
        .map(|h| h.height())
        .unwrap_or(0);
    const EACH: usize = 8;
    let total = 4 * EACH;

    let submit = |s: usize| async move {
        let mut heights = vec![];
        for i in 0..EACH {
            let blobs: Vec<_> = (0..3)
                .map(|k| make_blob(namespace, vec![(s * 31 + i * 7 + k) as u8; 16 * 1024]))
                .collect();
            heights.push(
                client
                    .blob_submit(&blobs, TxConfig::default())
                    .await
                    .expect("submit"),
            );
        }
        heights
    };
    let read = || async move {
        let mut seen = BTreeMap::new();
        let mut next = start + 1;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while seen.len() < total && tokio::time::Instant::now() < deadline {
            let head = client
                .header_network_head()
                .await
                .map(|h| h.height())
                .unwrap_or(0);
            while next <= head {
                let header = client
                    .header_get_by_height(next)
                    .await
                    .expect("published header");
                let blobs = client
                    .blob_get_all(next, &[namespace])
                    .await
                    .ok()
                    .flatten()
                    .map_or(0, |b| b.len());
                seen.insert(next, (header.time(), header.dah.hash(), blobs));
                next += 1;
            }
        }
        seen
    };
    // 4 submitters and 3 eager readers, all concurrent
    let (s0, s1, s2, s3, r0, r1, r2) = tokio::join!(
        submit(0),
        submit(1),
        submit(2),
        submit(3),
        read(),
        read(),
        read()
    );
    let heights: Vec<u64> = [s0, s1, s2, s3].concat();
    let views = [r0, r1, r2];

    let mut unique = heights.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), total, "every submission gets its own height");

    for h in heights {
        let header = client.header_get_by_height(h).await.unwrap();
        let blobs = client
            .blob_get_all(h, &[namespace])
            .await
            .unwrap()
            .unwrap()
            .len();
        assert_eq!(blobs, 3);
        for v in &views {
            let (time, root, n) = v.get(&h).expect("eager reader saw every height");
            assert_eq!(
                *n, blobs,
                "height {h}: eager reader saw {n} blobs, final {blobs}"
            );
            assert_eq!(
                *time,
                header.time(),
                "height {h}: header time changed after publish"
            );
            assert_eq!(
                *root,
                header.dah.hash(),
                "height {h}: data root changed after publish"
            );
        }
    }
}
