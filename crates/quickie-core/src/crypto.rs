//! UKEY2 (P-256 / SHA-512) key agreement and the D2D SecureMessage layer
//! (AES-256-CBC + HMAC-SHA256) used once the handshake completes.

use aes::Aes256;
use cbc::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use p256::ecdh::EphemeralSecret;
use p256::elliptic_curve::sec1::{FromEncodedPoint, ToEncodedPoint};
use p256::{EncodedPoint, PublicKey};
use prost::Message;
use rand::RngCore;
use rand::rngs::OsRng;
use sha2::{Digest, Sha256, Sha512};

use crate::error::{Error, Result};
use crate::proto::securegcm::{
    self, DeviceToDeviceMessage, GcmMetadata, Ukey2ClientFinished, Ukey2ClientInit,
    Ukey2HandshakeCipher, Ukey2Message, Ukey2ServerInit, ukey2_client_init::CipherCommitment,
    ukey2_message,
};
use crate::proto::securemessage::{
    EcP256PublicKey, EncScheme, GenericPublicKey, Header, HeaderAndBody, PublicKeyType,
    SecureMessage, SigScheme,
};

pub const NEXT_PROTOCOL: &str = "AES_256_CBC-HMAC_SHA256";

type HmacSha256 = Hmac<Sha256>;

fn hkdf(ikm: &[u8], salt: &[u8], info: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    Hkdf::<Sha256>::new(Some(salt), ikm)
        .expand(info, &mut out)
        .expect("32 bytes is a valid HKDF-SHA256 length");
    out
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    OsRng.fill_bytes(&mut b);
    b
}

/// Encode a big-endian unsigned coordinate as a protobuf "two's complement"
/// integer: prepend 0x00 when the high bit is set.
fn signed_be(bytes: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(33);
    if bytes[0] & 0x80 != 0 {
        v.push(0);
    }
    v.extend_from_slice(bytes);
    v
}

/// Normalize a two's-complement coordinate back to exactly 32 bytes.
fn coord32(bytes: &[u8]) -> Result<[u8; 32]> {
    let trimmed = if bytes.len() > 32 {
        &bytes[bytes.len() - 32..]
    } else {
        bytes
    };
    let mut out = [0u8; 32];
    out[32 - trimmed.len()..].copy_from_slice(trimmed);
    Ok(out)
}

fn encode_public_key(pk: &PublicKey) -> Vec<u8> {
    let point = pk.to_encoded_point(false);
    GenericPublicKey {
        r#type: PublicKeyType::EcP256 as i32,
        ec_p256_public_key: Some(EcP256PublicKey {
            x: signed_be(point.x().expect("uncompressed point")),
            y: signed_be(point.y().expect("uncompressed point")),
        }),
        ..Default::default()
    }
    .encode_to_vec()
}

fn decode_public_key(bytes: &[u8]) -> Result<PublicKey> {
    let gpk = GenericPublicKey::decode(bytes)?;
    let ec = gpk
        .ec_p256_public_key
        .ok_or(Error::Protocol("peer key is not P-256"))?;
    let x = coord32(&ec.x)?;
    let y = coord32(&ec.y)?;
    let point = EncodedPoint::from_affine_coordinates(&x.into(), &y.into(), false);
    Option::from(PublicKey::from_encoded_point(&point))
        .ok_or(Error::Protocol("invalid peer public key"))
}

/// Derive the PIN shown to users from the UKEY2 auth string.
pub fn pin_from_auth_string(auth: &[u8]) -> String {
    let mut hash: i32 = 0;
    let mut mult: i32 = 1;
    for &b in auth {
        hash = (hash + (b as i8 as i32) * mult) % 9973;
        mult = (mult * 31) % 9973;
    }
    format!("{:04}", hash.abs())
}

fn wrap_ukey(kind: ukey2_message::Type, data: Vec<u8>) -> Vec<u8> {
    Ukey2Message {
        message_type: Some(kind as i32),
        message_data: Some(data),
    }
    .encode_to_vec()
}

fn unwrap_ukey(raw: &[u8], expected: ukey2_message::Type) -> Result<Vec<u8>> {
    let msg = Ukey2Message::decode(raw)?;
    if msg.message_type() == ukey2_message::Type::Alert {
        let alert = securegcm::Ukey2Alert::decode(msg.message_data())?;
        return Err(Error::Ukey2Alert(format!("{:?}", alert.r#type())));
    }
    if msg.message_type() != expected {
        return Err(Error::Protocol("unexpected UKEY2 message type"));
    }
    Ok(msg.message_data.unwrap_or_default())
}

/// Client (sender / initiator) side of the handshake.
pub struct Ukey2Client {
    secret: EphemeralSecret,
    pub client_init: Vec<u8>,
    pub client_finish: Vec<u8>,
}

impl Ukey2Client {
    pub fn new() -> Self {
        let secret = EphemeralSecret::random(&mut OsRng);
        let finish_inner = Ukey2ClientFinished {
            public_key: Some(encode_public_key(&secret.public_key())),
        };
        let client_finish = wrap_ukey(
            ukey2_message::Type::ClientFinish,
            finish_inner.encode_to_vec(),
        );
        let commitment = Sha512::digest(&client_finish).to_vec();
        let init = Ukey2ClientInit {
            version: Some(1),
            random: Some(random_bytes::<32>().to_vec()),
            cipher_commitments: vec![CipherCommitment {
                handshake_cipher: Some(Ukey2HandshakeCipher::P256Sha512 as i32),
                commitment: Some(commitment),
            }],
            next_protocol: Some(NEXT_PROTOCOL.into()),
        };
        let client_init = wrap_ukey(ukey2_message::Type::ClientInit, init.encode_to_vec());
        Self {
            secret,
            client_init,
            client_finish,
        }
    }

    /// Process the raw ServerInit frame and derive session keys.
    pub fn finish(self, server_init_raw: &[u8]) -> Result<SessionKeys> {
        let data = unwrap_ukey(server_init_raw, ukey2_message::Type::ServerInit)?;
        let init = Ukey2ServerInit::decode(data.as_slice())?;
        if init.version() != 1 {
            return Err(Error::Protocol("unsupported UKEY2 version"));
        }
        if init.random().len() != 32 {
            return Err(Error::Protocol("bad UKEY2 server random"));
        }
        if init.handshake_cipher() != Ukey2HandshakeCipher::P256Sha512 {
            return Err(Error::Protocol("unsupported UKEY2 cipher"));
        }
        let peer = decode_public_key(init.public_key())?;
        let shared = self.secret.diffie_hellman(&peer);
        Ok(SessionKeys::derive(
            shared.raw_secret_bytes(),
            &self.client_init,
            server_init_raw,
            Role::Client,
        ))
    }
}

impl Default for Ukey2Client {
    fn default() -> Self {
        Self::new()
    }
}

/// Server (receiver) side of the handshake.
pub struct Ukey2Server {
    secret: EphemeralSecret,
    commitment: Vec<u8>,
    client_init: Vec<u8>,
    pub server_init: Vec<u8>,
}

impl Ukey2Server {
    /// Validate ClientInit and produce our ServerInit.
    pub fn new(client_init_raw: &[u8]) -> Result<Self> {
        let data = unwrap_ukey(client_init_raw, ukey2_message::Type::ClientInit)?;
        let init = Ukey2ClientInit::decode(data.as_slice())?;
        if init.version() != 1 {
            return Err(Error::Protocol("unsupported UKEY2 version"));
        }
        if init.random().len() != 32 {
            return Err(Error::Protocol("bad UKEY2 client random"));
        }
        if init.next_protocol() != NEXT_PROTOCOL {
            return Err(Error::Protocol("unsupported UKEY2 next protocol"));
        }
        let commitment = init
            .cipher_commitments
            .iter()
            .find(|c| c.handshake_cipher() == Ukey2HandshakeCipher::P256Sha512)
            .map(|c| c.commitment().to_vec())
            .ok_or(Error::Protocol("peer does not offer P256_SHA512"))?;

        let secret = EphemeralSecret::random(&mut OsRng);
        let server_init = wrap_ukey(
            ukey2_message::Type::ServerInit,
            Ukey2ServerInit {
                version: Some(1),
                random: Some(random_bytes::<32>().to_vec()),
                handshake_cipher: Some(Ukey2HandshakeCipher::P256Sha512 as i32),
                public_key: Some(encode_public_key(&secret.public_key())),
            }
            .encode_to_vec(),
        );
        Ok(Self {
            secret,
            commitment,
            client_init: client_init_raw.to_vec(),
            server_init,
        })
    }

    /// Verify the ClientFinished commitment and derive session keys.
    pub fn finish(self, client_finish_raw: &[u8]) -> Result<SessionKeys> {
        if Sha512::digest(client_finish_raw).as_slice() != self.commitment.as_slice() {
            return Err(Error::Protocol("UKEY2 commitment mismatch"));
        }
        let data = unwrap_ukey(client_finish_raw, ukey2_message::Type::ClientFinish)?;
        let fin = Ukey2ClientFinished::decode(data.as_slice())?;
        let peer = decode_public_key(fin.public_key())?;
        let shared = self.secret.diffie_hellman(&peer);
        Ok(SessionKeys::derive(
            shared.raw_secret_bytes(),
            &self.client_init,
            &self.server_init,
            Role::Server,
        ))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Client,
    Server,
}

/// Keys derived from the handshake. Split into independent send/receive
/// halves so reading and writing can happen on different tasks.
pub struct SessionKeys {
    pub pin: String,
    pub auth_string: [u8; 32],
    pub sender: Sealer,
    pub receiver: Opener,
}

impl SessionKeys {
    fn derive(dhs: &[u8], client_init: &[u8], server_init: &[u8], role: Role) -> Self {
        let derived = Sha256::digest(dhs);
        let mut info = client_init.to_vec();
        info.extend_from_slice(server_init);
        let auth_string = hkdf(&derived, b"UKEY2 v1 auth", &info);
        let next_secret = hkdf(&derived, b"UKEY2 v1 next", &info);

        let d2d_salt = Sha256::digest(b"D2D");
        let client_key = hkdf(&next_secret, &d2d_salt, b"client");
        let server_key = hkdf(&next_secret, &d2d_salt, b"server");

        let sm_salt = Sha256::digest(b"SecureMessage");
        let client_enc = hkdf(&client_key, &sm_salt, b"ENC:2");
        let client_mac = hkdf(&client_key, &sm_salt, b"SIG:1");
        let server_enc = hkdf(&server_key, &sm_salt, b"ENC:2");
        let server_mac = hkdf(&server_key, &sm_salt, b"SIG:1");

        let (send, recv) = match role {
            Role::Client => ((client_enc, client_mac), (server_enc, server_mac)),
            Role::Server => ((server_enc, server_mac), (client_enc, client_mac)),
        };
        Self {
            pin: pin_from_auth_string(&auth_string),
            auth_string,
            sender: Sealer {
                enc_key: send.0,
                mac_key: send.1,
                seq: 0,
            },
            receiver: Opener {
                dec_key: recv.0,
                mac_key: recv.1,
                seq: 0,
            },
        }
    }
}

/// Encrypts outgoing D2D messages.
pub struct Sealer {
    enc_key: [u8; 32],
    mac_key: [u8; 32],
    seq: i32,
}

impl Sealer {
    pub fn seal(&mut self, plaintext: &[u8]) -> Vec<u8> {
        self.seq += 1;
        let d2d = DeviceToDeviceMessage {
            message: Some(plaintext.to_vec()),
            sequence_number: Some(self.seq),
        };
        let iv = random_bytes::<16>();
        let body = cbc::Encryptor::<Aes256>::new(&self.enc_key.into(), &iv.into())
            .encrypt_padded_vec_mut::<Pkcs7>(&d2d.encode_to_vec());
        let header_and_body = HeaderAndBody {
            header: Header {
                signature_scheme: SigScheme::HmacSha256 as i32,
                encryption_scheme: EncScheme::Aes256Cbc as i32,
                iv: Some(iv.to_vec()),
                public_metadata: Some(
                    GcmMetadata {
                        r#type: securegcm::Type::DeviceToDeviceMessage as i32,
                        version: Some(1),
                    }
                    .encode_to_vec(),
                ),
                ..Default::default()
            },
            body,
        }
        .encode_to_vec();
        let mut mac = HmacSha256::new_from_slice(&self.mac_key).expect("any key length works");
        mac.update(&header_and_body);
        SecureMessage {
            header_and_body,
            signature: mac.finalize().into_bytes().to_vec(),
        }
        .encode_to_vec()
    }
}

/// Verifies and decrypts incoming D2D messages.
pub struct Opener {
    dec_key: [u8; 32],
    mac_key: [u8; 32],
    seq: i32,
}

impl Opener {
    pub fn open(&mut self, raw: &[u8]) -> Result<Vec<u8>> {
        let sm = SecureMessage::decode(raw)?;
        let mut mac = HmacSha256::new_from_slice(&self.mac_key).expect("any key length works");
        mac.update(&sm.header_and_body);
        mac.verify_slice(&sm.signature)
            .map_err(|_| Error::Protocol("bad message signature"))?;
        let hb = HeaderAndBody::decode(sm.header_and_body.as_slice())?;
        let iv: [u8; 16] = hb
            .header
            .iv()
            .try_into()
            .map_err(|_| Error::Protocol("bad IV length"))?;
        let plain = cbc::Decryptor::<Aes256>::new(&self.dec_key.into(), &iv.into())
            .decrypt_padded_vec_mut::<Pkcs7>(&hb.body)
            .map_err(|_| Error::Protocol("bad padding"))?;
        let d2d = DeviceToDeviceMessage::decode(plain.as_slice())?;
        self.seq += 1;
        if d2d.sequence_number() != self.seq {
            return Err(Error::Protocol("out-of-order message sequence number"));
        }
        Ok(d2d.message.unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake_and_channel_roundtrip() {
        let client = Ukey2Client::new();
        let server = Ukey2Server::new(&client.client_init).unwrap();
        let server_init = server.server_init.clone();
        let client_finish = client.client_finish.clone();
        let mut ck = client.finish(&server_init).unwrap();
        let mut sk = server.finish(&client_finish).unwrap();
        assert_eq!(ck.pin, sk.pin);
        assert_eq!(ck.auth_string, sk.auth_string);

        for msg in [&b"hello"[..], &[0u8; 1000][..], b""] {
            let sealed = ck.sender.seal(msg);
            assert_eq!(sk.receiver.open(&sealed).unwrap(), msg);
            let sealed = sk.sender.seal(msg);
            assert_eq!(ck.receiver.open(&sealed).unwrap(), msg);
        }
    }

    #[test]
    fn tampering_is_rejected() {
        let client = Ukey2Client::new();
        let server = Ukey2Server::new(&client.client_init).unwrap();
        let si = server.server_init.clone();
        let cf = client.client_finish.clone();
        let mut ck = client.finish(&si).unwrap();
        let mut sk = server.finish(&cf).unwrap();
        let mut sealed = ck.sender.seal(b"secret");
        let n = sealed.len();
        sealed[n - 1] ^= 1;
        assert!(sk.receiver.open(&sealed).is_err());
    }

    #[test]
    fn bad_commitment_is_rejected() {
        let client = Ukey2Client::new();
        let other = Ukey2Client::new();
        let server = Ukey2Server::new(&client.client_init).unwrap();
        assert!(server.finish(&other.client_finish).is_err());
    }

    #[test]
    fn coordinates_roundtrip_with_sign_byte() {
        let secret = EphemeralSecret::random(&mut OsRng);
        let pk = secret.public_key();
        assert_eq!(decode_public_key(&encode_public_key(&pk)).unwrap(), pk);
    }
}
