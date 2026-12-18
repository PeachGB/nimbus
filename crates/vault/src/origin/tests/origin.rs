use super::*;

fn location(store: &str, key: &str) -> StorageLocation {
    StorageLocation {
        store: store.to_string(),
        key: key.to_string(),
    }
}

#[test]
fn storage_location_contains_equal_descendant_and_root_keys_but_not_sibling_prefixes() {
    let docs = location("s3:aws|bucket", "docs");
    assert!(docs.contains(&docs));
    assert!(docs.contains(&location("s3:aws|bucket", "docs/report")));
    assert!(docs.contains(&location("s3:aws|bucket", "docs/report/2026")));
    assert!(!docs.contains(&location("s3:aws|bucket", "docs2/report")));
    assert!(!docs.contains(&location("s3:aws|bucket", "report")));
    assert!(!docs.contains(&location("s3:aws|bucket", "")));

    let nested = location("s3:aws|bucket", "docs/report");
    assert!(!nested.contains(&docs));

    let root = location("s3:aws|bucket", "");
    assert!(root.contains(&root));
    assert!(root.contains(&docs));
    assert!(root.contains(&location("s3:aws|bucket", "docs/report")));
}

#[test]
fn storage_location_contains_requires_the_same_store() {
    let bucket_a = location("s3:aws|bucket-a", "docs");
    let bucket_b = location("s3:aws|bucket-b", "docs/report");
    let other_endpoint = location("s3:https://minio.local:9000|bucket-a", "docs/report");
    assert!(!bucket_a.contains(&bucket_b));
    assert!(!bucket_b.contains(&bucket_a));
    assert!(!bucket_a.contains(&other_endpoint));
    assert!(!location("s3:aws|bucket-a", "").contains(&bucket_b));
}
