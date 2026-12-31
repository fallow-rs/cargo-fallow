//! `cleartext-transport`: a request to a public host over `http://`.

use std::net::IpAddr;

use ra_ap_syntax::AstNode;
use ra_ap_syntax::ast;

use crate::security::Rule;
use crate::security::flow::{Flow, arguments, placeholders};
use crate::security::names::words;
use crate::security::scan::{Candidate, DigestUse, Scan};
use crate::security::value::Text;
use crate::structure::imports::Names;

/// The crates that send HTTP requests.
const CLIENTS: [&str; 10] = [
    "reqwest",
    "ureq",
    "minreq",
    "isahc",
    "surf",
    "attohttpc",
    "curl",
    "awc",
    "hyper_util",
    "http_req",
];
/// The methods of a client that take the URL as the first argument.
const REQUESTS: [&str; 7] = ["get", "post", "put", "patch", "delete", "head", "url"];

/// True when the file names an HTTP client crate.
pub fn has_client(file: &ast::SourceFile, names: &Names) -> bool {
    names.imports_from(&CLIENTS)
        || file
            .syntax()
            .descendants()
            .filter_map(ast::Path::cast)
            .any(|path| is_client_path(&names.resolve(&path)))
}

fn is_client_path(full: &[String]) -> bool {
    full.len() > 1 && CLIENTS.contains(&full[0].as_str())
}

/// Checks a method call such as `client.get(url)`.
pub fn method(scan: &mut Scan<'_>, flow: &Flow<'_>, call: &ast::MethodCallExpr) {
    if !scan.has_http_client {
        return;
    }
    let (Some(name), Some(receiver)) = (call.name_ref(), call.receiver()) else {
        return;
    };
    let args = arguments(call);
    let url = match name.text() {
        // `client.request(Method::GET, url)`.
        "request" => args.get(1),
        name if REQUESTS.contains(&name) => args.first(),
        _ => None,
    };
    if let Some(url) = url
        && is_client(flow, &receiver)
    {
        request(scan, flow, url);
    }
}

/// True when the receiver of a method is an HTTP client by its name or by its
/// constructor. A map has the same `get` method.
fn is_client(flow: &Flow<'_>, receiver: &ast::Expr) -> bool {
    receiver.syntax().descendants().any(|node| {
        if let Some(path) = ast::Path::cast(node.clone())
            && is_client_path(&flow.names.resolve(&path))
        {
            return true;
        }
        ast::NameRef::cast(node).is_some_and(|name| {
            words(name.text()).iter().any(|word| {
                matches!(
                    word.as_str(),
                    "client" | "http" | "agent" | "reqwest" | "easy" | "handle"
                )
            })
        })
    })
}

/// Checks a function call such as `reqwest::get(url)`.
pub fn call(scan: &mut Scan<'_>, flow: &Flow<'_>, call: &ast::CallExpr) {
    let Some(full) = flow.callee(call) else {
        return;
    };
    let (Some(first), Some(last)) = (full.first(), full.last()) else {
        return;
    };
    if CLIENTS.contains(&first.as_str())
        && REQUESTS.contains(&last.as_str())
        && let Some(url) = arguments(call).first()
    {
        request(scan, flow, url);
    }
}

/// The part of the finding id that names a URL. A host can hold a token, so no
/// output has it, and an id does not change with it.
const SUBJECT: &str = "http";

/// Hosts that serve a test page, or whose service has no `https://` URL for a
/// person to change to.
const HTTP_HOSTS: [&str; 5] = [
    "httpbin.org",
    "httpbingo.org",
    "httpforever.com",
    "ip-api.com",
    "windowsupdate.com",
];

fn is_http_host(host: &str) -> bool {
    HTTP_HOSTS
        .iter()
        .any(|name| host == *name || host.ends_with(&format!(".{name}")))
}

fn request(scan: &mut Scan<'_>, flow: &Flow<'_>, url: &ast::Expr) {
    let Some(text) = flow.eval(url).text else {
        return;
    };
    let Some(host) = public_host(&text.text) else {
        return;
    };
    scan.used_texts.insert(text.at);
    scan.found.push(Candidate {
        rule: Rule::CleartextTransport,
        high: !is_http_host(&host),
        at: url.syntax().text_range().start(),
        subject: SUBJECT.to_owned(),
        message: "The request to a public host has no encryption.".to_owned(),
        origin: None,
        digest: DigestUse::default(),
        library: None,
    });
}

/// Checks a literal that is one URL and that no known request uses.
pub fn literal(scan: &mut Scan<'_>, text: &Text) {
    if text.text.contains(char::is_whitespace) || scan.used_texts.contains(&text.at) {
        return;
    }
    if public_host(&text.text).is_some() {
        scan.found.push(Candidate {
            rule: Rule::CleartextTransport,
            high: false,
            at: text.at,
            subject: SUBJECT.to_owned(),
            message: "The URL of a public host uses `http://`.".to_owned(),
            origin: None,
            digest: DigestUse::default(),
            library: None,
        });
    }
}

/// Hosts whose URL is a name and not an address: XML namespaces, schemas,
/// licenses, and the reserved names of RFC 2606.
const NAME_HOSTS: [&str; 17] = [
    "w3.org",
    "xmlsoap.org",
    "openxmlformats.org",
    "schemas.microsoft.com",
    "ns.adobe.com",
    "purl.org",
    "json-schema.org",
    "apache.org",
    "opensource.org",
    "xml.org",
    "oasis-open.org",
    "gnu.org",
    "creativecommons.org",
    "freedesktop.org",
    "example.com",
    "example.org",
    "example.net",
];
/// Top-level names that no public server has.
const LOCAL_NAMES: [&str; 10] = [
    "localhost",
    "local",
    "internal",
    "lan",
    "home",
    "test",
    "example",
    "invalid",
    "localdomain",
    "arpa",
];
/// Parts of a host that must answer over plain HTTP: connectivity checks and
/// certificate status servers.
const PLAIN_PARTS: [&str; 8] = [
    "captive",
    "connectivitycheck",
    "detectportal",
    "msftconnecttest",
    "msftncsi",
    "neverssl",
    "ocsp",
    "crl",
];

/// The host of an `http://` URL, when a public server can have it.
fn public_host(url: &str) -> Option<String> {
    let rest = url.strip_prefix("http://")?;
    // A connectivity check must see the redirect of a captive portal.
    if rest.contains("generate_204") {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?;
    let host = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next()?,
        None => host.split(':').next()?,
    }
    .to_ascii_lowercase();
    if !placeholders(&host).0.is_empty() || host.contains(['{', '}', '$', '<', '%', '*']) {
        return None;
    }
    if let Ok(address) = host.parse::<IpAddr>() {
        return is_public(address).then_some(host);
    }
    let (_, top) = host.rsplit_once('.')?;
    let named = NAME_HOSTS
        .iter()
        .any(|name| host == *name || host.ends_with(&format!(".{name}")));
    let plain = PLAIN_PARTS.iter().any(|part| host.contains(part));
    let valid = top.len() >= 2 && top.chars().all(|c| c.is_ascii_alphabetic());
    (valid && !named && !plain && !LOCAL_NAMES.contains(&top)).then_some(host)
}

/// True for an address outside the local, private and documentation ranges.
const fn is_public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            !(v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_multicast()
                || (a == 100 && b >= 64 && b < 128))
        }
        // The local and documentation ranges of IPv6 are outside `2000::/3`,
        // or start with `2001:db8`.
        IpAddr::V6(v6) => {
            let [a, b, ..] = v6.segments();
            a & 0xe000 == 0x2000 && !(a == 0x2001 && b == 0x0db8)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_public_host_counts() {
        for url in [
            "http://api.service-host.io/v1",
            "http://user@downloads.host.dev:8080",
            "http://8.8.8.8/x",
            "http://[2606:4700::1111]/",
        ] {
            assert!(public_host(url).is_some(), "{url}");
        }
        for url in [
            "https://api.service-host.io",
            "http://localhost:80",
            "http://db",
            "http://printer.local",
            "http://192.168.1.1",
            "http://100.100.100.200/latest",
            "http://[::1]:3000",
            "http://www.w3.org/2000/svg",
            "http://{host}/x",
            "http://{}",
            "http://ocsp.host.dev",
            "http://foo.bar.test",
            "http://www.gstatic.com/generate_204",
        ] {
            assert_eq!(public_host(url), None, "{url}");
        }
    }
}
