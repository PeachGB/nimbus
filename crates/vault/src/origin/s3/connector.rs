//! `object_store` HTTP transport adapter over the crate's `reqwest` client.
//!
//! `object_store` is built without its `reqwest` feature on purpose: that feature (and the `aws`
//! one) pulls `aws-lc-rs`, which would compile a second TLS provider into the process. Its
//! `HttpConnector`/`HttpService` traits are public, though, so this module bridges them onto the
//! same `reqwest` 0.12 + rustls + ring client the HTTP origin uses. That also means S3 inherits
//! the shared timeouts and `[origin_config.tls]` trust settings (`ca_file` / `pin_sha256`)
//! without duplicating any client setup.
//!
//! The request body is converted through `http_body_util::BodyExt` as a stream (not collected
//! into one buffer), keeping `Content-Length` when `object_store` computed it. Response errors
//! and request failures become `object_store::client::HttpError` with a kind, so its retry
//! policy can tell timeouts and connect failures apart from decode errors.

use http_body_util::BodyExt;
use object_store::client::{
    ClientConfigKey, ClientOptions, HttpClient, HttpConnector, HttpError, HttpErrorKind,
    HttpResponse, HttpResponseBody, HttpService,
};
use object_store::{Error as StoreError, Result as StoreResult};

use crate::origin::http_client::{ClientSettings, build_client_with};

/// An [`HttpConnector`] that builds `object_store`'s HTTP client from a shared
/// [`ClientSettings`] instead of `object_store`'s own `reqwest` feature.
pub(crate) struct ReqwestConnector {
    settings: ClientSettings,
}

impl ReqwestConnector {
    pub(crate) fn new(settings: ClientSettings) -> Self {
        ReqwestConnector { settings }
    }
}

impl std::fmt::Debug for ReqwestConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReqwestConnector")
    }
}

impl HttpConnector for ReqwestConnector {
    fn connect(&self, options: &ClientOptions) -> StoreResult<HttpClient> {
        // `ClientOptions::get_config_value` returns the bool's `Display` spelling ("true"/
        // "false"), but parse the broader AWS-style boolean spellings here too so the transport
        // agrees with the builder's own `allow_http` option.
        let allow_http = options
            .get_config_value(&ClientConfigKey::AllowHttp)
            .as_deref()
            .is_some_and(|value| super::validate::parse_bool(value, "allow_http").unwrap_or(false));
        let client = build_client_with(&self.settings, !allow_http).map_err(|error| {
            StoreError::Generic {
                store: "HTTP client",
                source: Box::new(error),
            }
        })?;
        Ok(HttpClient::new(ReqwestHttpService { client }))
    }
}

/// The [`HttpService`] that performs `object_store` requests with a `reqwest::Client`.
#[derive(Debug)]
struct ReqwestHttpService {
    client: reqwest::Client,
}

#[async_trait::async_trait]
impl HttpService for ReqwestHttpService {
    async fn call(
        &self,
        request: http::Request<object_store::client::HttpRequestBody>,
    ) -> Result<HttpResponse, HttpError> {
        let (parts, body) = request.into_parts();
        let uri: reqwest::Url = parts
            .uri
            .to_string()
            .parse()
            .map_err(|error| HttpError::new(HttpErrorKind::Unknown, error))?;
        let content_length = body.content_length();
        let body = match body.as_bytes() {
            Some(bytes) => reqwest::Body::from(bytes.clone()),
            // `HttpRequestBody` is a `http_body::Body`; `into_data_stream` turns its `PutPayload`
            // frames into a stream without buffering the whole payload again.
            None => reqwest::Body::wrap_stream(body.into_data_stream()),
        };
        let mut request = reqwest::Request::new(parts.method, uri);
        *request.headers_mut() = parts.headers;
        // `object_store` normally sets Content-Length itself, and copying the headers above
        // preserves it. A streaming body without one would otherwise become chunked, which S3
        // does not accept for some operations, so restore it when the body length is known.
        if content_length > 0 && !request.headers().contains_key(http::header::CONTENT_LENGTH) {
            let value = http::HeaderValue::from_str(&content_length.to_string())
                .map_err(|error| HttpError::new(HttpErrorKind::Unknown, error))?;
            request
                .headers_mut()
                .insert(http::header::CONTENT_LENGTH, value);
        }
        *request.body_mut() = Some(body);

        let response = self
            .client
            .execute(request)
            .await
            .map_err(map_reqwest_error)?;
        // `reqwest::Body` implements `http_body::Body`, so `BodyExt::map_err` gives the response
        // body the error type object_store expects and the stream stays incremental.
        let response: http::Response<reqwest::Body> = response.into();
        let (parts, body) = response.into_parts();
        let body = HttpResponseBody::new(body.map_err(map_reqwest_error));
        Ok(HttpResponse::from_parts(parts, body))
    }
}

/// Maps a reqwest failure onto an `object_store` error kind and strips the URL so a signed
/// request URL never ends up in a displayed error.
///
/// Mirrors `object_store`'s own reqwest mapper: reqwest's top-level flags cover timeouts,
/// connect failures and decode failures, but a dropped or interrupted connection surfaces as a
/// nested `hyper::Error` (closed, incomplete message, body-write aborted) or an `io::Error`
/// (reset, aborted, broken pipe, unexpected EOF). Leaving those as `Unknown` would stop
/// `object_store` from retrying an idempotent request, so refine the kind through the source
/// chain exactly as `object_store` does.
pub(super) fn map_reqwest_error(error: reqwest::Error) -> HttpError {
    let mut kind = if error.is_timeout() {
        HttpErrorKind::Timeout
    } else if error.is_connect() {
        HttpErrorKind::Connect
    } else if error.is_decode() {
        HttpErrorKind::Decode
    } else {
        HttpErrorKind::Unknown
    };

    let mut source = std::error::Error::source(&error);
    while kind == HttpErrorKind::Unknown {
        let Some(err) = source else {
            break;
        };
        if let Some(hyper_error) = err.downcast_ref::<hyper::Error>() {
            if hyper_error.is_closed()
                || hyper_error.is_incomplete_message()
                || hyper_error.is_body_write_aborted()
            {
                kind = HttpErrorKind::Request;
            } else if hyper_error.is_timeout() {
                kind = HttpErrorKind::Timeout;
            }
        }
        if let Some(io_error) = err.downcast_ref::<std::io::Error>() {
            match io_error.kind() {
                std::io::ErrorKind::TimedOut => kind = HttpErrorKind::Timeout,
                std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::UnexpectedEof => kind = HttpErrorKind::Interrupted,
                _ => {}
            }
        }
        source = err.source();
    }
    HttpError::new(kind, error.without_url())
}
