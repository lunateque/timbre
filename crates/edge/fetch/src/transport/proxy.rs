//! Admin-configured outbound proxy tunnel handshakes (`http://` CONNECT and
//! `socks5h://` remote DNS) over raw `tokio::net::TcpStream`.

use super::proxy_parse::{
    ProxyConfig, ProxyScheme, encode_base64, is_safe_connect_host, proxy_err,
};
use crate::failures::FetchFailure;
use crate::url::{ParsedHost, ParsedUrl};
use std::net::{IpAddr, SocketAddr};
use timbre_kernel::Fallible;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, lookup_host};
use tokio::time::{Instant, timeout_at};

const MAX_CONNECT_RESPONSE_BYTES: usize = 8 * 1024;

/// Establish a TCP tunnel through `proxy` to `target` within `deadline`.
pub(crate) async fn connect_via_proxy(
    proxy: &ProxyConfig,
    target: &ParsedUrl,
    deadline: Instant,
) -> Fallible<TcpStream> {
    let mut tcp = connect_proxy_tcp(proxy, deadline).await?;
    match proxy.scheme {
        ProxyScheme::HttpConnect => {
            handshake_http_connect(&mut tcp, proxy, target, deadline).await?;
        }
        ProxyScheme::Socks5h => handshake_socks5h(&mut tcp, proxy, target, deadline).await?,
    }
    Ok(tcp)
}

async fn connect_proxy_tcp(proxy: &ProxyConfig, deadline: Instant) -> Fallible<TcpStream> {
    let addrs: Vec<SocketAddr> = match &proxy.host {
        ParsedHost::Ip(ip) => vec![SocketAddr::new(*ip, proxy.port)],
        ParsedHost::Domain(domain) => {
            timeout_at(deadline, lookup_host((domain.as_str(), proxy.port)))
                .await
                .map_err(|_| {
                    FetchFailure::Timeout {
                        host: domain.clone(),
                    }
                    .boxed()
                })?
                .map_err(|_| proxy_err("could not resolve proxy hostname"))?
                .collect()
        }
    };
    if addrs.is_empty() {
        return Err(proxy_err("proxy hostname resolved to zero addresses"));
    }
    let mut last_err = false;
    for addr in addrs {
        match timeout_at(deadline, TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(_)) => last_err = true,
            Err(_) => {
                return Err(FetchFailure::Timeout {
                    host: proxy.host.as_display_str(),
                }
                .boxed());
            }
        }
    }
    if last_err {
        Err(proxy_err("TCP connection to outbound proxy failed"))
    } else {
        Err(proxy_err("no proxy addresses available"))
    }
}

async fn handshake_http_connect(
    tcp: &mut TcpStream,
    proxy: &ProxyConfig,
    target: &ParsedUrl,
    deadline: Instant,
) -> Fallible {
    let authority_host = target.host.authority_host();
    if !is_safe_connect_host(&authority_host) {
        return Err(proxy_err("target hostname is not valid for HTTP CONNECT"));
    }
    let target_authority = format!("{authority_host}:{}", target.port);
    let mut req = format!("CONNECT {target_authority} HTTP/1.1\r\nHost: {target_authority}\r\n");
    if let Some(auth) = &proxy.auth {
        let (user, pass) = auth.expose();
        let encoded = encode_base64(format!("{user}:{pass}").as_bytes());
        req.push_str("Proxy-Authorization: Basic ");
        req.push_str(&encoded);
        req.push_str("\r\n");
    }
    req.push_str("\r\n");

    write_all_deadline(tcp, req.as_bytes(), deadline, "HTTP CONNECT write failed").await?;

    // Read one byte at a time until `\r\n\r\n` so zero tunneled TLS bytes are
    // ever buffered past the HTTP CONNECT response header.
    let mut resp = Vec::with_capacity(256);
    let mut byte = [0_u8; 1];
    loop {
        if resp.len() >= MAX_CONNECT_RESPONSE_BYTES {
            return Err(proxy_err("HTTP CONNECT response header exceeded 8 KiB"));
        }
        let n = timeout_at(deadline, tcp.read(&mut byte))
            .await
            .map_err(|_| {
                FetchFailure::Timeout {
                    host: target.host_str(),
                }
                .boxed()
            })?
            .map_err(|_| proxy_err("HTTP CONNECT response read failed"))?;
        if n == 0 {
            return Err(proxy_err("proxy closed connection during HTTP CONNECT"));
        }
        let [b] = byte;
        resp.push(b);
        if resp.ends_with(b"\r\n\r\n") {
            break;
        }
    }

    let status = parse_connect_status(&resp)?;
    if (200..300).contains(&status) {
        Ok(())
    } else if status == 407 {
        Err(FetchFailure::ProxyAuthFailed.boxed())
    } else {
        Err(proxy_err(format!("proxy CONNECT returned HTTP {status}")))
    }
}

async fn handshake_socks5h(
    tcp: &mut TcpStream,
    proxy: &ProxyConfig,
    target: &ParsedUrl,
    deadline: Instant,
) -> Fallible {
    let greeting: &[u8] = if proxy.auth.is_some() {
        &[0x05, 0x01, 0x02]
    } else {
        &[0x05, 0x01, 0x00]
    };
    write_all_deadline(tcp, greeting, deadline, "SOCKS5 greeting write failed").await?;
    let mut choice = [0_u8; 2];
    read_exact_deadline(tcp, &mut choice, deadline, "SOCKS5 greeting read failed").await?;
    let [greeting_ver, method] = choice;
    if greeting_ver != 0x05 {
        return Err(proxy_err("proxy did not answer with SOCKS5 version"));
    }
    match method {
        0x00 if proxy.auth.is_none() => {}
        0x02 => {
            let Some(auth) = &proxy.auth else {
                return Err(FetchFailure::ProxyAuthFailed.boxed());
            };
            let (user, pass) = auth.expose();
            let ulen = u8::try_from(user.len())
                .map_err(|_| proxy_err("SOCKS5 username exceeds 255 bytes"))?;
            let plen = u8::try_from(pass.len())
                .map_err(|_| proxy_err("SOCKS5 password exceeds 255 bytes"))?;
            let mut auth_msg = Vec::with_capacity(3 + user.len() + pass.len());
            auth_msg.push(0x01);
            auth_msg.push(ulen);
            auth_msg.extend_from_slice(user.as_bytes());
            auth_msg.push(plen);
            auth_msg.extend_from_slice(pass.as_bytes());
            write_all_deadline(tcp, &auth_msg, deadline, "SOCKS5 auth write failed").await?;
            let mut auth_resp = [0_u8; 2];
            read_exact_deadline(tcp, &mut auth_resp, deadline, "SOCKS5 auth read failed").await?;
            if auth_resp != [0x01, 0x00] {
                return Err(FetchFailure::ProxyAuthFailed.boxed());
            }
        }
        0xFF => return Err(FetchFailure::ProxyAuthFailed.boxed()),
        _ => return Err(proxy_err("proxy selected unsupported SOCKS5 auth method")),
    }

    let mut req = Vec::with_capacity(32);
    req.extend_from_slice(&[0x05, 0x01, 0x00]);
    match &target.host {
        ParsedHost::Domain(domain) => {
            let len = u8::try_from(domain.len())
                .map_err(|_| proxy_err("destination domain exceeds SOCKS5 255-byte limit"))?;
            req.push(0x03);
            req.push(len);
            req.extend_from_slice(domain.as_bytes());
        }
        ParsedHost::Ip(IpAddr::V4(v4)) => {
            req.push(0x01);
            req.extend_from_slice(&v4.octets());
        }
        ParsedHost::Ip(IpAddr::V6(v6)) => {
            req.push(0x04);
            req.extend_from_slice(&v6.octets());
        }
    }
    req.extend_from_slice(&target.port.to_be_bytes());
    write_all_deadline(tcp, &req, deadline, "SOCKS5 connect write failed").await?;

    let mut reply_hdr = [0_u8; 4];
    read_exact_deadline(tcp, &mut reply_hdr, deadline, "SOCKS5 reply read failed").await?;
    let [reply_ver, rep, _rsv, atyp] = reply_hdr;
    if reply_ver != 0x05 {
        return Err(proxy_err("invalid SOCKS5 reply version"));
    }
    if rep != 0x00 {
        return Err(proxy_err(socks5_rep_message(rep)));
    }

    // Drain BND.ADDR and 2-byte BND.PORT completely so TLS starts on byte 0.
    match atyp {
        0x01 => {
            let mut tail = [0_u8; 6];
            read_exact_deadline(tcp, &mut tail, deadline, "SOCKS5 IPv4 bind read failed").await?;
        }
        0x04 => {
            let mut tail = [0_u8; 18];
            read_exact_deadline(tcp, &mut tail, deadline, "SOCKS5 IPv6 bind read failed").await?;
        }
        0x03 => {
            let mut len_buf = [0_u8; 1];
            read_exact_deadline(tcp, &mut len_buf, deadline, "SOCKS5 domain len read failed")
                .await?;
            let [domain_len] = len_buf;
            let mut tail = vec![0_u8; usize::from(domain_len) + 2];
            read_exact_deadline(tcp, &mut tail, deadline, "SOCKS5 domain bind read failed").await?;
        }
        _ => return Err(proxy_err("SOCKS5 reply contained unknown address type")),
    }
    Ok(())
}

async fn write_all_deadline(
    tcp: &mut TcpStream,
    buf: &[u8],
    deadline: Instant,
    err_msg: &'static str,
) -> Fallible {
    timeout_at(deadline, tcp.write_all(buf))
        .await
        .map_err(|_| {
            FetchFailure::Timeout {
                host: "proxy".to_owned(),
            }
            .boxed()
        })?
        .map_err(|_| proxy_err(err_msg))
}

async fn read_exact_deadline(
    tcp: &mut TcpStream,
    buf: &mut [u8],
    deadline: Instant,
    err_msg: &'static str,
) -> Fallible {
    timeout_at(deadline, tcp.read_exact(buf))
        .await
        .map_err(|_| {
            FetchFailure::Timeout {
                host: "proxy".to_owned(),
            }
            .boxed()
        })?
        .map_err(|_| proxy_err(err_msg))?;
    Ok(())
}

fn parse_connect_status(resp: &[u8]) -> Fallible<u16> {
    let first_line = resp
        .split(|&b| b == b'\n')
        .next()
        .unwrap_or(resp)
        .strip_suffix(b"\r")
        .unwrap_or(resp);
    let line = std::str::from_utf8(first_line)
        .map_err(|_| proxy_err("HTTP CONNECT status line is not UTF-8"))?;
    let mut parts = line.split_ascii_whitespace();
    let version = parts.next().unwrap_or("");
    let code_str = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/1.") || code_str.len() != 3 {
        return Err(proxy_err("malformed HTTP CONNECT response status line"));
    }
    code_str
        .parse::<u16>()
        .map_err(|_| proxy_err("invalid HTTP CONNECT status code"))
}

const fn socks5_rep_message(rep: u8) -> &'static str {
    match rep {
        0x01 => "SOCKS5 general server failure",
        0x02 => "SOCKS5 connection not allowed by ruleset",
        0x03 => "SOCKS5 network unreachable",
        0x04 => "SOCKS5 host unreachable",
        0x05 => "SOCKS5 connection refused",
        0x06 => "SOCKS5 TTL expired",
        0x07 => "SOCKS5 command not supported",
        0x08 => "SOCKS5 address type not supported",
        _ => "SOCKS5 connect rejected",
    }
}
