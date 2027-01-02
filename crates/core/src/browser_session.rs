//! Hand a signed-in session to the user's browser.
//!
//! Another program cannot write browser cookies, but cookies ignore the port. A listener on the
//! site's own domain therefore sets them once and redirects to the page.

use std::{
    io::{Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{atomic::{AtomicBool, Ordering}, Arc},
    time::{Duration, Instant},
};

use anyhow::{anyhow, ensure, Context, Result};
use tokio_rustls::rustls::{
    self,
    crypto::ring,
    pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer},
};

const LIFETIME: Duration = Duration::from_secs(30);

fn tls_config(certificate: &Path, key: &Path) -> Result<Arc<rustls::ServerConfig>> {
    let chain = CertificateDer::pem_file_iter(certificate)?.collect::<Result<Vec<_>, _>>()?;
    Ok(Arc::new(
        rustls::ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(chain, PrivateKeyDer::from_pem_file(key)?)?,
    ))
}

/// Return an address that works once, within 30 seconds: it sets `cookies` (Set-Cookie values)
/// for `domain` and redirects to `target`. Pass the site's certificate and key for an HTTPS site,
/// because Secure cookies need it.
pub fn offer(domain: &str, tls: Option<(PathBuf, PathBuf)>, target: &str, cookies: &[String]) -> Result<String> {
    let printable = |text: &str| text.bytes().all(|byte| (b' '..=b'~').contains(&byte));
    ensure!(printable(target), "Invalid redirect address");
    let tls = tls.map(|(certificate, key)| tls_config(&certificate, &key)).transpose()
        .context("Could not read the site certificate")?;
    let mut random = [0; 24];
    ring::default_provider().secure_random.fill(&mut random)
        .map_err(|_| anyhow!("Could not generate a one-time address"))?;
    let path = format!("/{}", hex::encode(random));

    let mut response = format!(
        "HTTP/1.1 302 Found\r\nLocation: {target}\r\nCache-Control: no-store\r\n\
         Referrer-Policy: no-referrer\r\nContent-Length: 0\r\nConnection: close\r\n"
    );
    for cookie in cookies.iter().filter(|cookie| printable(cookie)) {
        response.push_str(&format!("Set-Cookie: {cookie}\r\n"));
    }
    response.push_str("\r\n");

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    listener.set_nonblocking(true)?;
    let scheme = if tls.is_some() { "https" } else { "http" };
    let url = format!("{scheme}://{domain}:{}{path}", listener.local_addr()?.port());

    let request = Arc::new(format!("GET {path} HTTP/1."));
    let response = Arc::new(response);
    let used = Arc::new(AtomicBool::new(false));
    std::thread::spawn(move || {
        let deadline = Instant::now() + LIFETIME;
        while Instant::now() < deadline && !used.load(Ordering::SeqCst) {
            let Ok((stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(30));
                continue;
            };
            let (tls, request, response, used) = (tls.clone(), request.clone(), response.clone(), used.clone());
            // Browsers also open idle connections, which must not delay the real request.
            std::thread::spawn(move || {
                let _ = serve(stream, tls, &request, &response, &used);
            });
        }
    });
    Ok(url)
}

fn serve(stream: TcpStream, tls: Option<Arc<rustls::ServerConfig>>, request: &str, response: &str, used: &AtomicBool) -> Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    match tls {
        Some(config) => {
            let mut stream = rustls::StreamOwned::new(rustls::ServerConnection::new(config)?, stream);
            answer(&mut stream, request, response, used)?;
            stream.conn.send_close_notify();
            stream.flush()?;
        }
        None => {
            let mut stream = stream;
            answer(&mut stream, request, response, used)?;
        }
    }
    Ok(())
}

fn answer(stream: &mut (impl Read + Write), request: &str, response: &str, used: &AtomicBool) -> Result<()> {
    let mut received = Vec::new();
    let mut buffer = [0; 2048];
    while !received.windows(4).any(|end| end == b"\r\n\r\n") {
        let count = stream.read(&mut buffer)?;
        ensure!(count > 0 && received.len() < 65536, "Incomplete request");
        received.extend_from_slice(&buffer[..count]);
    }
    let accepted = received.starts_with(request.as_bytes()) && !used.swap(true, Ordering::SeqCst);
    stream.write_all(if accepted {
        response.as_bytes()
    } else {
        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    })?;
    Ok(stream.flush()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(url: &str) -> reqwest::Result<reqwest::blocking::Response> {
        let parsed = reqwest::Url::parse(url).unwrap();
        reqwest::blocking::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .danger_accept_invalid_certs(true)
            .resolve(parsed.host_str().unwrap(), (Ipv4Addr::LOCALHOST, parsed.port().unwrap()).into())
            .build()?
            .get(url)
            .send()
    }

    #[test]
    fn hands_the_session_over_once() {
        let cookies = ["a=1; Path=/; HttpOnly".to_string(), "bad=1\r\nX-Injected: 1".to_string(), "b=2; Path=/wp-admin".to_string()];
        let url = offer("shop.test", None, "http://shop.test/wp-admin/", &cookies).unwrap();
        // An idle connection and a wrong path must not use up the address.
        let port = reqwest::Url::parse(&url).unwrap().port().unwrap();
        let _idle = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        assert_eq!(get(&format!("http://shop.test:{port}/favicon.ico")).unwrap().status(), 404);

        let response = get(&url).unwrap();
        assert_eq!(response.status(), 302);
        assert_eq!(response.headers()["location"], "http://shop.test/wp-admin/");
        let set: Vec<_> = response.headers().get_all("set-cookie").iter().map(|value| value.to_str().unwrap()).collect();
        assert_eq!(set, ["a=1; Path=/; HttpOnly", "b=2; Path=/wp-admin"]);
        assert!(get(&url).map_or(true, |again| again.status() == 404));
    }

    #[test]
    fn uses_the_site_certificate_for_https() {
        let dir = std::env::temp_dir().join(format!("devstack-session-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let key = rcgen::KeyPair::generate().unwrap();
        let certificate = rcgen::CertificateParams::new(vec!["shop.test".to_owned()]).unwrap().self_signed(&key).unwrap();
        let files = (dir.join("shop.crt"), dir.join("shop.key"));
        std::fs::write(&files.0, certificate.pem()).unwrap();
        std::fs::write(&files.1, key.serialize_pem()).unwrap();
        let url = offer("shop.test", Some(files), "https://shop.test/admin/", &["s=1; Secure".into()]).unwrap();
        let _ = std::fs::remove_dir_all(dir);
        assert!(url.starts_with("https://shop.test:"));
        let response = get(&url).unwrap();
        assert_eq!(response.headers()["set-cookie"], "s=1; Secure");
    }
}
