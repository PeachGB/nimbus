use super::*;
use std::collections::HashMap;

fn values(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

#[test]
fn s3_origin_kind_collects_a_bucket_and_optional_connection_fields() {
    let specs = OriginKind::S3.fields();
    let keys: Vec<&str> = specs.iter().map(|spec| spec.key).collect();
    assert_eq!(keys, ["bucket", "region", "endpoint", "prefix", "profile"]);
    assert_eq!(specs.iter().filter(|spec| !spec.optional).count(), 1);
    assert!(specs.iter().all(|spec| !spec.path_completable));

    let built = OriginKind::S3.build(&values(&[
        ("bucket", "my-bucket"),
        ("region", "eu-west-1"),
        ("endpoint", ""),
        ("prefix", "backups/nimbus"),
        ("profile", ""),
    ]));
    match built {
        OriginConfig::S3 {
            bucket,
            region,
            endpoint,
            prefix,
            profile,
            tls,
        } => {
            assert_eq!(bucket, "my-bucket");
            assert_eq!(region.as_deref(), Some("eu-west-1"));
            assert_eq!(endpoint, None);
            assert_eq!(prefix.as_deref(), Some("backups/nimbus"));
            assert_eq!(profile, None);
            assert!(tls.is_none());
        }
        _ => panic!("expected an s3 origin"),
    }
}

#[test]
fn origin_kind_all_lists_s3_alongside_the_other_origin_kinds() {
    assert_eq!(OriginKind::ALL.len(), 5);
    assert!(OriginKind::ALL.contains(&OriginKind::S3));
    assert!(OriginKind::S3.label().starts_with("s3 —"));
}
