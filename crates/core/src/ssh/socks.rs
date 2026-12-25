//! The SOCKS protocol: as a client for reaching a server through a proxy, and as a
//! server for SOCKS tunnels.

use std::{
    io::{Error, ErrorKind, Result},
    net::{Ipv4Addr, Ipv6Addr},
};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

fn bad(text: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidData, text.into())
}

/// Asks a SOCKS5 proxy to connect to `host:port`. The proxy looks the name up.
pub async fn connect<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    host: &str,
    port: u16,
    login: Option<(&str, &str)>,
) -> Result<()> {
    let methods: &[u8] = if login.is_some() { &[5, 2, 0, 2] } else { &[5, 1, 0] };
    stream.write_all(methods).await?;
    let mut reply = [0; 2];
    stream.read_exact(&mut reply).await?;
    match (reply, login) {
        ([5, 0], _) => {}
        ([5, 2], Some((user, password))) => {
            let field = |text: &str| {
                u8::try_from(text.len()).map_err(|_| bad("the proxy username or password is too long"))
            };
            let mut message = vec![1, field(user)?];
            message.extend(user.as_bytes());
            message.push(field(password)?);
            message.extend(password.as_bytes());
            stream.write_all(&message).await?;
            stream.read_exact(&mut reply).await?;
            if reply[1] != 0 {
                return Err(bad("the proxy rejected the username or password"));
            }
        }
        ([5, _], None) => return Err(bad("the proxy needs a username and password")),
        ([5, _], _) => return Err(bad("the proxy does not accept this kind of login")),
        _ => return Err(bad("this is not a SOCKS5 proxy")),
    }

    let mut request = vec![5, 1, 0];
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        request.push(1);
        request.extend(ip.octets());
    } else if let Ok(ip) = host.trim_matches(['[', ']']).parse::<Ipv6Addr>() {
        request.push(4);
        request.extend(ip.octets());
    } else {
        let len = u8::try_from(host.len()).map_err(|_| bad("the host name is too long"))?;
        request.extend([3, len]);
        request.extend(host.as_bytes());
    }
    request.extend(port.to_be_bytes());
    stream.write_all(&request).await?;

    let mut head = [0; 4];
    stream.read_exact(&mut head).await?;
    if head[1] != 0 {
        return Err(bad(match head[1] {
            2 => "the proxy does not allow this connection",
            3 => "the proxy cannot reach that network",
            4 => "the proxy cannot find or reach the server",
            5 => "the server refused the proxy's connection",
            _ => "the proxy could not connect to the server",
        }));
    }
    read_address(stream, head[3]).await?;
    stream.read_u16().await?;
    Ok(())
}

async fn read_address<S: AsyncRead + Unpin>(stream: &mut S, kind: u8) -> Result<String> {
    Ok(match kind {
        1 => Ipv4Addr::from(stream.read_u32().await?).to_string(),
        4 => Ipv6Addr::from(stream.read_u128().await?).to_string(),
        3 => {
            let mut name = vec![0; usize::from(stream.read_u8().await?)];
            stream.read_exact(&mut name).await?;
            String::from_utf8(name).map_err(|_| bad("bad host name"))?
        }
        _ => return Err(bad("bad address type")),
    })
}

/// Text up to a zero byte, for SOCKS4.
async fn read_text<S: AsyncRead + Unpin>(stream: &mut S) -> Result<String> {
    let mut text = Vec::new();
    while text.len() <= 255 {
        match stream.read_u8().await? {
            0 => return String::from_utf8(text).map_err(|_| bad("bad text")),
            byte => text.push(byte),
        }
    }
    Err(bad("text too long"))
}

pub enum Version {
    Four,
    Five,
}

/// Reads what a program wants to reach. Follow with [`answer`].
pub async fn accept<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S) -> Result<(Version, String, u16)> {
    match stream.read_u8().await? {
        5 => {
            let mut methods = vec![0; usize::from(stream.read_u8().await?)];
            stream.read_exact(&mut methods).await?;
            if !methods.contains(&0) {
                stream.write_all(&[5, 0xff]).await?;
                return Err(bad("the program insists on a login"));
            }
            stream.write_all(&[5, 0]).await?;
            let mut head = [0; 4];
            stream.read_exact(&mut head).await?;
            if head[1] != 1 {
                stream.write_all(&[5, 7, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
                return Err(bad("only outgoing connections are supported"));
            }
            let host = read_address(stream, head[3]).await?;
            Ok((Version::Five, host, stream.read_u16().await?))
        }
        4 => {
            let command = stream.read_u8().await?;
            let port = stream.read_u16().await?;
            let ip = stream.read_u32().await?;
            read_text(stream).await?;
            if command != 1 {
                return Err(bad("only outgoing connections are supported"));
            }
            // 0.0.0.x means a host name follows.
            let host = if (1..256).contains(&ip) {
                read_text(stream).await?
            } else {
                Ipv4Addr::from(ip).to_string()
            };
            Ok((Version::Four, host, port))
        }
        _ => Err(bad("this is not a SOCKS request")),
    }
}

pub async fn answer<S: AsyncWrite + Unpin>(stream: &mut S, version: Version, ok: bool) -> Result<()> {
    match version {
        Version::Five => stream.write_all(&[5, if ok { 0 } else { 5 }, 0, 1, 0, 0, 0, 0, 0, 0]).await,
        Version::Four => stream.write_all(&[0, if ok { 90 } else { 91 }, 0, 0, 0, 0, 0, 0]).await,
    }
}
