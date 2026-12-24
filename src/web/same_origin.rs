//! Rejects requests that a website could have made through the user's browser. Binding to loopback
//! isn't enough: a page can send cross-site requests, or rebind its own hostname to 127.0.0.1.

use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Arc;

use axum::{
    extract::{Request, State},
    http::{HeaderMap, HeaderName, StatusCode, Uri, header, uri::Authority},
    middleware::Next,
    response::{IntoResponse, Response},
};

pub async fn check_source(
    State(allowed_hosts): State<Arc<[String]>>,
    request: Request,
    next: Next,
) -> Response {
    match validate(request.uri(), request.headers(), &allowed_hosts) {
        Ok(()) => next.run(request).await,
        Err(message) => {
            log::warn!("rejected request: {message}");
            (StatusCode::FORBIDDEN, message).into_response()
        }
    }
}

fn validate(uri: &Uri, headers: &HeaderMap, allowed_hosts: &[String]) -> Result<(), String> {
    let host_header = single_header(headers, header::HOST)?.ok_or("missing Host header")?;
    let host = HostPort::parse(host_header)
        .filter(|host| host.is_rebind_proof() || host.is_listed(allowed_hosts))
        .ok_or_else(|| not_allowed("host", host_header))?;

    // an absolute-form request target takes precedence over Host, so they can't be allowed to differ
    if let Some(target) = uri.authority()
        && HostPort::parse(target.as_str()).as_ref() != Some(&host)
    {
        return Err(not_allowed("request target", target.as_str()));
    }

    // browsers leave Origin out of same-origin GETs, and other clients never send it
    let Some(origin_header) = single_header(headers, header::ORIGIN)? else {
        return Ok(());
    };
    let is_allowed = parse_origin(origin_header).is_some_and(|(origin, default_port)| {
        // a proxy may have replaced Host with our own address, so a listed origin needn't match it
        origin.is_listed(allowed_hosts)
            || (origin.name == host.name
                && origin.port.unwrap_or(default_port) == host.port.unwrap_or(default_port))
    });
    if is_allowed {
        Ok(())
    } else {
        Err(not_allowed("origin", origin_header))
    }
}

fn not_allowed(kind: &str, value: &str) -> String {
    format!(
        "{kind} {value:?} is not allowed. If you use GG through a proxy, add its hostname to gg.web.allowed-hosts."
    )
}

fn single_header(headers: &HeaderMap, name: HeaderName) -> Result<Option<&str>, String> {
    let mut values = headers.get_all(&name).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(format!("multiple {name} headers"));
    }
    value
        .to_str()
        .map(Some)
        .map_err(|_| format!("invalid {name} header"))
}

/// `None` includes the opaque origin, "null"
fn parse_origin(origin: &str) -> Option<(HostPort, u16)> {
    let (scheme, authority) = origin.split_once("://")?;
    let default_port = match scheme {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    Some((HostPort::parse(authority)?, default_port))
}

#[derive(PartialEq)]
struct HostPort {
    name: String,
    port: Option<u16>,
}

impl HostPort {
    fn parse(text: &str) -> Option<Self> {
        // userinfo is never valid here, and Authority::host() would skip over it
        if text.contains('@') {
            return None;
        }
        let authority: Authority = text.parse().ok()?;
        let name = authority.host();
        let port = match &text[name.len()..] {
            "" => None,
            suffix => Some(suffix.strip_prefix(':')?.parse().ok()?),
        };
        Some(Self {
            name: name.to_ascii_lowercase(),
            port,
        })
    }

    // the port isn't checked, as it's different when forwarded over ssh. any IP address will do,
    // because rebinding needs a DNS name
    fn is_rebind_proof(&self) -> bool {
        let ipv6 = self
            .name
            .strip_prefix('[')
            .and_then(|name| name.strip_suffix(']'));
        match ipv6 {
            Some(ipv6) => ipv6.parse::<Ipv6Addr>().is_ok(),
            None => self.name == "localhost" || self.name.parse::<Ipv4Addr>().is_ok(),
        }
    }

    fn is_listed(&self, allowed_hosts: &[String]) -> bool {
        allowed_hosts
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(&self.name))
    }
}

#[cfg(all(test, not(feature = "ts-rs")))]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn check(target: &str, headers: &[(HeaderName, &str)]) -> Result<(), String> {
        let mut map = HeaderMap::new();
        for (name, value) in headers {
            map.append(name, HeaderValue::from_str(value).unwrap());
        }
        validate(
            &target.parse().unwrap(),
            &map,
            &["GG.example".to_owned(), "192.168.1.5".to_owned()],
        )
    }

    #[test]
    fn host_policy() {
        for host in [
            "127.0.0.1:8080",
            "127.0.0.1",
            "localhost:8080",
            "LocalHost:9000",
            "[::1]:8080",
            "192.168.1.9:9000",
            "gg.example",
            "GG.Example:8443",
        ] {
            assert_eq!(check("/", &[(header::HOST, host)]), Ok(()), "{host}");
        }

        for host in [
            "",
            ":8080",
            "attacker.example:8080",
            "localhost.attacker.example",
            "127.0.0.1.attacker.example",
            "sub.gg.example",
            "notgg.example",
            "gg.example.attacker.example",
            "attacker@localhost",
            "localhost@attacker.example",
            "user@",
            "localhost:port",
            "localhost:",
            "localhost:99999",
            "localhost/path",
            "localhost, attacker.example",
            "[::1",
            "[attacker.example]:8080",
        ] {
            assert!(check("/", &[(header::HOST, host)]).is_err(), "{host}");
        }

        assert!(check("/", &[]).is_err());
        assert!(
            check(
                "/",
                &[
                    (header::HOST, "localhost:8080"),
                    (header::HOST, "attacker.example")
                ]
            )
            .is_err()
        );
    }

    #[test]
    fn origin_policy() {
        for (host, origin) in [
            ("127.0.0.1:8080", "http://127.0.0.1:8080"),
            ("localhost:9000", "http://localhost:9000"),
            ("[::1]:8080", "http://[::1]:8080"),
            // default ports, which either side may omit
            ("localhost", "http://localhost"),
            ("localhost:80", "http://localhost"),
            ("192.168.1.9:443", "https://192.168.1.9"),
            // proxies which pass Host through, drop its port, or replace it
            ("gg.example", "https://gg.example"),
            ("gg.example", "https://gg.example:8443"),
            ("127.0.0.1:8080", "https://gg.example"),
            ("127.0.0.1:8080", "http://192.168.1.5"),
        ] {
            assert_eq!(
                check("/", &[(header::HOST, host), (header::ORIGIN, origin)]),
                Ok(()),
                "{host} {origin}"
            );
        }

        for (host, origin) in [
            ("127.0.0.1:8080", "https://attacker.example"),
            ("attacker.example:8080", "http://attacker.example:8080"),
            ("attacker.example:8080", "https://gg.example"),
            // other servers on this machine
            ("localhost:8080", "http://localhost:3000"),
            ("localhost:8080", "http://localhost"),
            ("localhost:8080", "http://127.0.0.1:8080"),
            ("localhost:80", "https://localhost"),
            ("127.0.0.1:8080", "null"),
            ("127.0.0.1:8080", ""),
            ("127.0.0.1:8080", "127.0.0.1:8080"),
            ("127.0.0.1:8080", "file://"),
            ("127.0.0.1:8080", "ftp://127.0.0.1:8080"),
            ("127.0.0.1:8080", "http://x@127.0.0.1:8080"),
            ("127.0.0.1:8080", "http://127.0.0.1:8080/"),
        ] {
            assert!(
                check("/", &[(header::HOST, host), (header::ORIGIN, origin)]).is_err(),
                "{host} {origin}"
            );
        }

        assert!(
            check(
                "/",
                &[
                    (header::HOST, "localhost:8080"),
                    (header::ORIGIN, "http://localhost:8080"),
                    (header::ORIGIN, "https://attacker.example")
                ]
            )
            .is_err()
        );
    }

    #[test]
    fn absolute_target_must_match_host() {
        let host = [(header::HOST, "localhost:8080")];
        assert_eq!(check("http://localhost:8080/api/events", &host), Ok(()));
        assert!(check("http://attacker.example:8080/api/events", &host).is_err());
        assert!(check("http://localhost:3000/", &host).is_err());
        assert!(check("http://localhost:8080/", &[]).is_err());
    }
}
