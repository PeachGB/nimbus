//! Validation for S3 configuration and environment values.
//!
//! Values that reach `AmazonS3Builder` or a request URL must be checked here, while the vault
//! opens, rather than letting malformed input panic or fail later inside `object_store`/`reqwest`
//! (`Url::parse`, request validation, or URL construction). Config-style errors use the same
//! `s3: …` prefix as the rest of the origin's configuration errors.

use crate::{VaultResult, error::VaultError};

fn invalid(message: impl std::fmt::Display) -> VaultError {
    VaultError::Generic(format!("s3: {message}"))
}

/// Validates a bucket name for path-style and virtual-host requests.
///
/// The rule is deliberately narrower than AWS's full bucket naming policy (so common MinIO and
/// S3-compatible bucket names are accepted) but excludes whitespace, control characters, path or
/// query separators and anything that could break URL construction or authority parsing:
/// non-empty, at most 63 characters, ASCII `[A-Za-z0-9._-]`, and no leading or trailing `.`/`-`.
pub(super) fn bucket(raw: &str) -> VaultResult<String> {
    if raw.is_empty() {
        return Err(invalid("bucket must not be empty"));
    }
    if raw.len() > 63 {
        return Err(invalid(format!(
            "bucket {raw:?} is longer than 63 characters"
        )));
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return Err(invalid(format!(
            "bucket {raw:?} must contain only ASCII letters, digits, '.', '-' or '_'"
        )));
    }
    if raw.starts_with(['.', '-']) || raw.ends_with(['.', '-']) {
        return Err(invalid(format!(
            "bucket {raw:?} must not start or end with '.' or '-'"
        )));
    }
    Ok(raw.to_string())
}

/// Validates a region as a realistic AWS/S3-compatible region name: one or more non-empty labels
/// separated by `-`, each containing only ASCII letters or digits, so the name starts and ends
/// with an alphanumeric and has no empty labels. This accepts `us-east-1`, `auto` (R2),
/// `cn-north-1`, `us-gov-west-1`, etc., and rejects punctuation-only values such as `...`, `.`
/// or `-`, leading/trailing hyphens or dots, and names that would be invalid DNS/URL labels.
pub(super) fn region(raw: &str, field: &str) -> VaultResult<String> {
    if raw.is_empty() || raw != raw.trim() {
        return Err(invalid(format!(
            "{field} {raw:?} must be a non-empty region name without surrounding whitespace"
        )));
    }
    if !raw
        .split('-')
        .all(|label| !label.is_empty() && label.bytes().all(|byte| byte.is_ascii_alphanumeric()))
    {
        return Err(invalid(format!(
            "{field} {raw:?} must be hyphen-separated ASCII letter/digit labels, starting and \
             ending with a letter or digit"
        )));
    }
    Ok(raw.to_string())
}

/// `region` for an optional configured value: absent is fine, present must be valid (empty is
/// not treated as absent here; callers only pass values that were actually configured).
pub(super) fn optional_region(raw: Option<&str>, field: &str) -> VaultResult<Option<String>> {
    raw.map(|value| region(value, field)).transpose()
}

/// Validates an endpoint URL at open time so `object_store`/reqwest never see a malformed URL.
///
/// Only `http://` and `https://` are accepted; the host must be present, and userinfo, queries and
/// fragments are refused. An endpoint with embedded credentials would silently put secrets in a
/// config we treat as secret-free, and queries/fragments do not make sense as an S3 base URL.
pub(super) fn endpoint(raw: &str, field: &str) -> VaultResult<reqwest::Url> {
    if raw.is_empty() || raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(invalid(format!(
            "{field} {raw:?} must not be empty or contain whitespace or control characters"
        )));
    }
    let url = reqwest::Url::parse(raw)
        .map_err(|error| invalid(format!("{field} {raw:?} is not a valid URL: {error}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(invalid(format!(
            "{field} {raw:?} must start with http:// or https://"
        )));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(invalid(format!("{field} {raw:?} has no host")));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(invalid(format!(
            "{field} {raw:?} must not include a username or password"
        )));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(invalid(format!(
            "{field} {raw:?} must not include a query or fragment"
        )));
    }
    Ok(url)
}

/// `endpoint` for an optional configured value.
pub(super) fn optional_endpoint(
    raw: Option<&str>,
    field: &str,
) -> VaultResult<Option<reqwest::Url>> {
    raw.map(|value| endpoint(value, field)).transpose()
}

/// Validates an AWS profile name before it is looked up as an INI section. Profile names may
/// contain spaces, but not be empty, padded with whitespace, contain control characters, or
/// include section brackets that would make the section lookup ambiguous.
pub(super) fn profile_name(raw: &str) -> VaultResult<String> {
    if raw.trim().is_empty()
        || raw != raw.trim()
        || raw.chars().any(|c| c.is_control() || c == '[' || c == ']')
    {
        return Err(invalid(format!(
            "profile {raw:?} must be a non-empty name without control characters or brackets"
        )));
    }
    Ok(raw.to_string())
}

/// `profile_name` for an optional configured value.
pub(super) fn optional_profile(raw: Option<&str>, _field: &str) -> VaultResult<Option<String>> {
    raw.map(profile_name).transpose()
}

/// Parses the boolean spellings accepted by `AWS_ALLOW_HTTP` (and object_store's boolean config):
/// `true/false`, `1/0`, `yes/no`, `on/off`, case-insensitively.
pub(super) fn parse_bool(raw: &str, field: &str) -> VaultResult<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        _ => Err(invalid(format!(
            "{field} must be a boolean (true/false, 1/0, yes/no or on/off), got {raw:?}"
        ))),
    }
}

/// `parse_bool` for an optional environment value.
pub(super) fn optional_bool(raw: Option<&str>, field: &str) -> VaultResult<Option<bool>> {
    raw.map(|value| parse_bool(value, field)).transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_validation_accepts_common_names_and_rejects_url_hostile_ones() {
        for good in ["bucket", "my-bucket", "nimbus.test", "minio_bucket", "A1"] {
            assert!(bucket(good).is_ok(), "{good:?}");
        }
        for bad in [
            "",
            "bad bucket",
            "bad/bucket",
            "bad\\bucket",
            "bad?bucket",
            "bad#bucket",
            "bad%bucket",
            ".bad",
            "-bad",
            "bad.",
            "bad-",
        ] {
            assert!(bucket(bad).is_err(), "{bad:?}");
        }
        assert!(bucket(&"a".repeat(64)).is_err());
    }

    #[test]
    fn region_validation_accepts_real_region_names_and_rejects_punctuation_only_values() {
        for good in [
            "us-east-1",
            "us-west-2",
            "eu-central-1",
            "ap-southeast-2",
            "cn-north-1",
            "us-gov-west-1",
            "us-iso-east-1",
            "auto",
            "local",
        ] {
            assert!(region(good, "region").is_ok(), "{good:?}");
        }
        for bad in [
            "",
            " ",
            "...",
            ".",
            "-",
            "--",
            "..",
            ".us-east-1",
            "us-east-1.",
            "-us-east-1",
            "us-east-1-",
            "us..east",
            "us--east-1",
            "us_east_1",
            "bad region",
            " bad",
            "bad ",
            "bad/region",
            "bad:region",
            "bad?region",
            "bad#region",
        ] {
            assert!(region(bad, "region").is_err(), "{bad:?}");
        }
    }

    #[test]
    fn endpoint_validation_parses_urls_and_refuses_credentials_queries_and_fragments() {
        for good in [
            "http://127.0.0.1:9000",
            "https://s3.example.com",
            "https://example.com/base",
        ] {
            assert!(endpoint(good, "endpoint").is_ok(), "{good:?}");
        }
        for bad in [
            "http://",
            "https://",
            "http://[bad",
            "http://exa mple.com",
            "http://example.com/nl\n",
            "http://user:pass@example.com",
            "http://example.com?list-type=2",
            "http://example.com#frag",
            "ftp://example.com",
            "http://example.com:bad",
        ] {
            assert!(endpoint(bad, "endpoint").is_err(), "{bad:?}");
        }
    }

    #[test]
    fn profile_names_reject_padding_controls_and_brackets() {
        assert!(profile_name("work").is_ok());
        assert!(profile_name("my profile").is_ok());
        for bad in [
            "",
            " ",
            " work",
            "work ",
            "bad\nprofile",
            "bad[profile",
            "bad]profile",
        ] {
            assert!(profile_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn booleans_accept_the_aws_spellings() {
        for good in ["true", "TRUE", "1", "yes", "on"] {
            assert!(parse_bool(good, "flag").unwrap(), "{good:?}");
        }
        for good in ["false", "0", "no", "off"] {
            assert!(!parse_bool(good, "flag").unwrap(), "{good:?}");
        }
        for bad in ["", "maybe", "2"] {
            assert!(parse_bool(bad, "flag").is_err(), "{bad:?}");
        }
    }
}
