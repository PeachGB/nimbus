use super::*;

#[test]
fn empty_and_known_hashes_match_the_sha256_test_vectors() {
    assert_eq!(sha256_hex(b""), EMPTY_SHA256);
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn streaming_hasher_matches_one_shot_hashing() {
    let mut hasher = ContentHasher::new();
    hasher.update(b"hel");
    hasher.update(b"");
    hasher.update(b"lo");
    assert_eq!(hasher.finish(), sha256_hex(b"hello"));
}

#[test]
fn normalize_accepts_either_case_and_rejects_non_sha256() {
    assert_eq!(normalize(EMPTY_SHA256), Some(EMPTY_SHA256.to_string()));
    assert_eq!(
        normalize(&format!("  {}  ", EMPTY_SHA256.to_ascii_uppercase())),
        Some(EMPTY_SHA256.to_string())
    );
    assert_eq!(normalize("5d41402abc4b2a76b9719d911017c592"), None);
    assert_eq!(normalize(&"a".repeat(63)), None);
    assert_eq!(normalize(&"g".repeat(64)), None);
}

#[test]
fn is_canonical_requires_lowercase_hex() {
    assert!(is_canonical(EMPTY_SHA256));
    assert!(!is_canonical(&EMPTY_SHA256.to_ascii_uppercase()));
    assert!(!is_canonical("abc"));
}
