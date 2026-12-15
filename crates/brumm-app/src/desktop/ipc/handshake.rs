//! Mutual proof of the profile token before any message crosses the socket:
//!
//! 1. daemon → window: [`Challenge`] (a fresh nonce),
//! 2. window → daemon: [`Hello`] (its build, its own nonce, a keyed hash over both nonces),
//! 3. daemon → window: [`Welcome`] (its keyed hash and whether the window may attach).
//!
//! A peer without the token can neither read the daemon's events nor, by squatting the socket
//! name, receive the window's commands: each side checks the other's proof before trusting it.

use std::{io, path::Path, time::Duration};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};

use super::{read_frame, token, token::Token, write_frame};

/// A stuck or silent peer must not hold a connection slot.
pub const TIMEOUT: Duration = Duration::from_secs(5);

const NONCE_BYTES: usize = 32;
type Nonce = [u8; NONCE_BYTES];
type Proof = [u8; blake3::OUT_LEN];

const CLIENT_LABEL: &[u8] = b"brumm-ipc v1 window";
const SERVER_LABEL: &[u8] = b"brumm-ipc v1 daemon";

#[derive(Serialize, Deserialize)]
struct Challenge {
    nonce: Nonce,
}

#[derive(Serialize, Deserialize)]
struct Hello {
    build: String,
    nonce: Nonce,
    proof: Proof,
}

#[derive(Serialize, Deserialize)]
struct Welcome {
    proof: Proof,
    answer: Answer,
}

/// The daemon's verdict on a window that proved the token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Answer {
    /// The connection now carries this window's commands and events.
    Attached,
    /// Another window is open; the daemon brought it to the front.
    AlreadyOpen,
    /// The daemon runs a different build: it is quitting, start a new one.
    Outdated,
}

/// The daemon's side up to the verdict, which the caller decides from the window's build.
pub struct Verified {
    pub build: String,
    server_nonce: Nonce,
    client_nonce: Nonce,
}

fn proof(token: &Token, label: &[u8], verified: (&Nonce, &Nonce, &str)) -> Proof {
    let (server_nonce, client_nonce, build) = verified;
    let mut hasher = blake3::Hasher::new_keyed(token);
    hasher.update(label);
    hasher.update(server_nonce);
    hasher.update(client_nonce);
    hasher.update(build.as_bytes());
    *hasher.finalize().as_bytes()
}

/// Constant time: `blake3::Hash` equality does not stop at the first differing byte.
fn proof_matches(expected: Proof, received: Proof) -> bool {
    blake3::Hash::from(expected) == blake3::Hash::from(received)
}

fn refused() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "ipc proof mismatch")
}

/// Daemon: challenges the window and checks its proof.
pub async fn challenge(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    token: &Token,
) -> io::Result<Verified> {
    let server_nonce: Nonce = rand::random();
    write_frame(
        stream,
        &Challenge {
            nonce: server_nonce,
        },
    )
    .await?;
    let hello: Hello = read_frame(stream).await?;
    let expected = proof(
        token,
        CLIENT_LABEL,
        (&server_nonce, &hello.nonce, &hello.build),
    );
    if !proof_matches(expected, hello.proof) {
        return Err(refused());
    }
    Ok(Verified {
        build: hello.build,
        server_nonce,
        client_nonce: hello.nonce,
    })
}

/// Daemon: proves the token in turn and gives the verdict.
pub async fn welcome(
    stream: &mut (impl AsyncWrite + Unpin),
    token: &Token,
    verified: &Verified,
    answer: Answer,
) -> io::Result<()> {
    let proof = proof(
        token,
        SERVER_LABEL,
        (
            &verified.server_nonce,
            &verified.client_nonce,
            &verified.build,
        ),
    );
    write_frame(stream, &Welcome { proof, answer }).await
}

/// Window: answers the challenge with the profile's token and checks the daemon's proof.
pub async fn connect(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    data_dir: &Path,
    build: &str,
) -> io::Result<Answer> {
    let challenge: Challenge = read_frame(stream).await?;
    // Read after the daemon answered: it renews the token before it listens.
    let token = token::read(data_dir)?;
    respond(stream, &token, challenge, build).await
}

async fn respond(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    token: &Token,
    challenge: Challenge,
    build: &str,
) -> io::Result<Answer> {
    let client_nonce: Nonce = rand::random();
    let nonces = (&challenge.nonce, &client_nonce, build);
    let hello = Hello {
        build: build.to_owned(),
        nonce: client_nonce,
        proof: proof(token, CLIENT_LABEL, nonces),
    };
    write_frame(stream, &hello).await?;
    let welcome: Welcome = read_frame(stream).await?;
    if !proof_matches(proof(token, SERVER_LABEL, nonces), welcome.proof) {
        return Err(refused());
    }
    Ok(welcome.answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUILD: &str = "v0.1.0 · test";

    async fn run(client_token: Token, server_token: Token) -> (io::Result<Answer>, bool) {
        let (mut client, mut server) = tokio::io::duplex(4096);
        let daemon = async move {
            let verified = challenge(&mut server, &server_token).await;
            let accepted = verified.is_ok();
            if let Ok(verified) = verified {
                let _ = welcome(&mut server, &server_token, &verified, Answer::Attached).await;
            }
            accepted
        };
        let window = async move {
            let challenge: Challenge = read_frame(&mut client).await?;
            respond(&mut client, &client_token, challenge, BUILD).await
        };
        let (answer, accepted) = tokio::join!(window, daemon);
        (answer, accepted)
    }

    #[tokio::test]
    async fn same_token_attaches() {
        let token = [7; token::TOKEN_BYTES];
        let (answer, accepted) = run(token, token).await;
        assert!(accepted);
        assert_eq!(answer.unwrap(), Answer::Attached);
    }

    #[tokio::test]
    async fn wrong_token_is_refused_by_the_daemon() {
        let (answer, accepted) = run([1; token::TOKEN_BYTES], [2; token::TOKEN_BYTES]).await;
        assert!(!accepted);
        assert!(answer.is_err());
    }

    #[tokio::test]
    async fn a_daemon_without_the_token_is_not_trusted() {
        let token = [3; token::TOKEN_BYTES];
        let (mut client, mut server) = tokio::io::duplex(4096);
        let impostor = async move {
            write_frame(
                &mut server,
                &Challenge {
                    nonce: [0; NONCE_BYTES],
                },
            )
            .await
            .unwrap();
            let _hello: Hello = read_frame(&mut server).await.unwrap();
            let forged = Welcome {
                proof: [0; blake3::OUT_LEN],
                answer: Answer::Attached,
            };
            write_frame(&mut server, &forged).await.unwrap();
        };
        let window = async move {
            let challenge: Challenge = read_frame(&mut client).await?;
            respond(&mut client, &token, challenge, BUILD).await
        };
        let (answer, ()) = tokio::join!(window, impostor);
        assert_eq!(answer.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }
}
