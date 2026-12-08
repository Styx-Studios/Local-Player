#[cfg(feature = "alloc")]
use alloc::{boxed::Box, format, string::ToString, vec::Vec};

use core::marker::PhantomData;

use pki_types::PrivateKeyDer;
// fork R3: `rsa` 0.10. Its key decoding, hash and signature traits are the next RustCrypto generation
// (`pkcs8` 0.11, `sha2` 0.11, `signature` 3), taken from its re-exports: the crate's own `pkcs8`,
// `sha2` and `signature` are the older ones, which `rsa` 0.10's types do not implement.
use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::pkcs8::DecodePrivateKey;
use rsa::sha2::{Sha256, Sha384, Sha512};
use rsa::signature::SignatureEncoding;
use rsa::PrivateKey as RsaPrivateKey;
use rustls::sign::{Signer, SigningKey};
use rustls::{SignatureAlgorithm, SignatureScheme};

const ALL_RSA_SCHEMES: &[SignatureScheme] = &[
    SignatureScheme::RSA_PSS_SHA512,
    SignatureScheme::RSA_PSS_SHA384,
    SignatureScheme::RSA_PSS_SHA256,
    SignatureScheme::RSA_PKCS1_SHA512,
    SignatureScheme::RSA_PKCS1_SHA384,
    SignatureScheme::RSA_PKCS1_SHA256,
];

#[derive(Debug)]
pub struct RsaSigningKey(RsaPrivateKey);

impl TryFrom<&PrivateKeyDer<'_>> for RsaSigningKey {
    type Error = rustls::Error;

    fn try_from(value: &PrivateKeyDer<'_>) -> Result<Self, Self::Error> {
        let pkey = match value {
            PrivateKeyDer::Pkcs8(der) => RsaPrivateKey::from_pkcs8_der(der.secret_pkcs8_der())
                .map_err(|e| format!("failed to decrypt private key: {e}")),
            PrivateKeyDer::Pkcs1(der) => RsaPrivateKey::from_pkcs1_der(der.secret_pkcs1_der())
                .map_err(|e| format!("failed to decrypt private key: {e}")),
            PrivateKeyDer::Sec1(_) => Err("RSA does not support SEC-1 key".to_string()),
            _ => Err("not supported".into()),
        };

        pkey.map(Self).map_err(rustls::Error::General)
    }
}

impl SigningKey for RsaSigningKey {
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
        ALL_RSA_SCHEMES
            .iter()
            .find(|scheme| offered.contains(scheme))
            .and_then(|&scheme| {
                // fork R3: `rsa` 0.10 signs through `signature` 3's `Signer`, which draws the PSS salt
                // and the blinding factor from the OS RNG (its `getrandom` feature); the crate's
                // `GenericRandomizedSigner` is bound to `signature` 2 and `rand_core` 0.6.
                macro_rules! signer {
                    ($key:ty) => {{
                        Some(Box::new(RsaSigner {
                            key: <$key>::new(self.0.clone()),
                            scheme,
                            _signature: PhantomData,
                        }) as Box<_>)
                    }};
                }

                match scheme {
                    SignatureScheme::RSA_PSS_SHA512 => signer! {rsa::pss::SigningKey::<Sha512>},
                    SignatureScheme::RSA_PSS_SHA384 => signer! {rsa::pss::SigningKey::<Sha384>},
                    SignatureScheme::RSA_PSS_SHA256 => signer! {rsa::pss::SigningKey::<Sha256>},
                    SignatureScheme::RSA_PKCS1_SHA512 => {
                        signer! {rsa::pkcs1v15::SigningKey::<Sha512>}
                    }
                    SignatureScheme::RSA_PKCS1_SHA384 => {
                        signer! {rsa::pkcs1v15::SigningKey::<Sha384>}
                    }
                    SignatureScheme::RSA_PKCS1_SHA256 => {
                        signer! {rsa::pkcs1v15::SigningKey::<Sha256>}
                    }
                    _ => None,
                }
            })
    }

    fn algorithm(&self) -> SignatureAlgorithm {
        SignatureAlgorithm::RSA
    }
}

/// fork R3: a `rustls` signer over one of `rsa` 0.10's signing keys (`signature` 3).
#[derive(Debug)]
struct RsaSigner<T, S> {
    key: T,
    scheme: SignatureScheme,
    // `fn() -> S`: the signer makes signatures, it holds none (Send and Sync whatever `S` is).
    _signature: PhantomData<fn() -> S>,
}

impl<T, S> Signer for RsaSigner<T, S>
where
    T: rsa::signature::Signer<S> + Send + Sync + core::fmt::Debug,
    S: SignatureEncoding + core::fmt::Debug,
{
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, rustls::Error> {
        self.key
            .try_sign(message)
            .map_err(|_| rustls::Error::General("signing failed".into()))
            .map(|sig: S| sig.to_vec())
    }

    fn scheme(&self) -> SignatureScheme {
        self.scheme
    }
}
