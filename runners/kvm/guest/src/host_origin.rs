//! The host origin: the one place a workflow reaches outside the VM. Its
//! requests share one HTTP/2 connection over a stream `launch` hands the
//! runtime as `/runtara/host-origin` (never a socket), and the shim relays
//! them to the run channel with the run's credential, which the guest never
//! sees.
//!
//! Derived from Fenders' `runtime/guest` (Apache-2.0; see NOTICE).
use http_body_util::BodyExt;
use std::sync::OnceLock;
use tokio::sync::Mutex;
use wasmtime_wasi_http::{Error, WasiBody, io::TokioIo};

type Sender = hyper::client::conn::http2::SendRequest<WasiBody>;

// Opened once per runtime: every open of the path is the same stream.
static CHANNEL: OnceLock<Mutex<Option<Sender>>> = OnceLock::new();

#[derive(Clone)]
struct Spawn;

impl<F> hyper::rt::Executor<F> for Spawn
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    fn execute(&self, future: F) {
        tokio::spawn(future);
    }
}

/// The launch's host origin, `scheme://host:port`.
pub fn origin() -> Option<String> {
    std::env::var("RUNTARA_KVM_HOST_ORIGIN")
        .ok()
        .filter(|origin| !origin.is_empty())
}

/// A request's origin as [`origin`] writes one: `None` for any but plain
/// `http` and `https`, or an authority with user information.
pub fn origin_of(uri: &hyper::Uri) -> Option<String> {
    let scheme = uri.scheme_str()?;
    let port = match scheme {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    let authority = uri.authority().filter(|a| !a.as_str().contains('@'))?;
    Some(format!(
        "{scheme}://{}:{}",
        authority.host().to_ascii_lowercase(),
        authority.port_u16().unwrap_or(port)
    ))
}

fn unavailable() -> Error {
    Error::InternalError(Some("host origin unavailable".into()))
}

async fn sender() -> Result<Sender, Error> {
    let mut slot = CHANNEL.get_or_init(|| Mutex::new(None)).lock().await;
    if let Some(sender) = slot.as_ref() {
        return if sender.is_closed() {
            Err(Error::ConnectionTerminated)
        } else {
            Ok(sender.clone())
        };
    }
    let file = std::fs::File::open("/runtara/host-origin").map_err(|_| unavailable())?;
    let stream = std::os::unix::net::UnixStream::from(std::os::fd::OwnedFd::from(file));
    stream.set_nonblocking(true).map_err(|_| unavailable())?;
    let stream = tokio::net::UnixStream::from_std(stream).map_err(|_| unavailable())?;
    let (sender, connection) = hyper::client::conn::http2::Builder::new(Spawn)
        .handshake(TokioIo::new(stream))
        .await
        .map_err(|_| unavailable())?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    *slot = Some(sender.clone());
    Ok(sender)
}

/// No deadline of its own: the run's lifetime bounds the wait.
pub async fn send(
    mut request: hyper::Request<WasiBody>,
) -> Result<hyper::Response<WasiBody>, Error> {
    // HTTP/2 carries the authority in the URI, not a Host header.
    request.headers_mut().remove(hyper::header::HOST);
    *request.version_mut() = hyper::Version::HTTP_2;
    let mut sender = sender().await?;
    sender
        .ready()
        .await
        .map_err(|_| Error::ConnectionTerminated)?;
    let response = sender
        .send_request(request)
        .await
        .map_err(|_| Error::ConnectionTerminated)?;
    Ok(response.map(|body| body.map_err(|_| Error::ConnectionTerminated).boxed_unsync()))
}

#[cfg(test)]
mod tests {
    use super::origin_of;

    #[test]
    fn origins_are_scheme_host_and_port() {
        let of = |uri: &str| origin_of(&uri.parse().unwrap());
        assert_eq!(
            of("http://API.runtara.internal/v1/x").as_deref(),
            Some("http://api.runtara.internal:80")
        );
        assert_eq!(
            of("https://example.com:8443/").as_deref(),
            Some("https://example.com:8443")
        );
        assert_eq!(of("http://user@api.runtara.internal/"), None);
        assert_eq!(of("ftp://api.runtara.internal/"), None);
        assert_eq!(of("/relative"), None);
    }
}
