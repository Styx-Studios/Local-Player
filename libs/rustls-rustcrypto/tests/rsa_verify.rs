//! fork R3 (PATCHES.md): the RSA signature schemes of the provider, after the move to `rsa` 0.10.
//!
//! Known-answer vectors, made with OpenSSL 4.1.0 (independent of the code under test) on 2026-12-08:
//!
//! ```text
//! openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out key.pem
//! openssl rsa -in key.pem -RSAPublicKey_out -outform DER          # PUBLIC_KEY (PKCS#1)
//! openssl pkey -in key.pem -outform DER                           # PRIVATE_KEY (PKCS#8)
//! openssl dgst -sha256 -sign key.pem msg.bin                      # PKCS1_SHA256 (and -sha384, -sha512)
//! openssl dgst -sha256 -sigopt rsa_padding_mode:pss -sigopt rsa_pss_saltlen:digest \
//!     -sign key.pem msg.bin                                       # PSS_SHA256 (and -sha384, -sha512)
//! openssl dgst -sha256 -sigopt rsa_padding_mode:pss -sigopt rsa_pss_saltlen:max \
//!     -sign key.pem msg.bin                                       # PSS_SHA256_MAX_SALT
//! ```
//!
//! The key is a throwaway made for these tests only. The schemes are reached the way rustls reaches
//! them, through `provider().signature_verification_algorithms`, so the mapping is checked as well.

use pki_types::{alg_id, PrivateKeyDer, PrivatePkcs8KeyDer, SignatureVerificationAlgorithm};
use rustls::SignatureScheme;

const MESSAGE: &[u8] = b"rustls-rustcrypto fork R3: known-answer test message";

/// The RSAPublicKey (PKCS#1 DER): what rustls hands a verifier for an `rsaEncryption` key.
const PUBLIC_KEY: &str = "\
    3082010a0282010100aed900a6658bcb601e51879a9523dc6158ef494b221e8dd28cce71fb359353f2461a6425118c15\
    66c0477fd53dcb5e552c2ce04ede6331ba0c3ac9e1dbd922c1e8bfa4f4abef1b9767dac15af41e3cd688cc4a22c83d1d\
    f64e4d8927d8643cefc964e1c5d4b95957271e92853eea35aefb73e78b34caf3dee3371bd7dc42e99a1d1dd8ee433095\
    90c48d86079fe2b5348092427570832213fcd0804aed8cacec9623c823827bfff66b577db4a48f949951bb62d8abd305\
    a495e09a99f4d5f496ec2aa2f9db8495b67566b3d5a75c2ea2415d66c7809f2a4eaa775b83f6acee9360b36c34e829f7\
    7880e368b69769cfa4b2061c902117e84abec77ef37feb57e50203010001";

/// The same key's private half (PKCS#8 DER), for the signing round trip.
const PRIVATE_KEY: &str = "\
    308204bd020100300d06092a864886f70d0101010500048204a7308204a30201000282010100aed900a6658bcb601e51\
    879a9523dc6158ef494b221e8dd28cce71fb359353f2461a6425118c1566c0477fd53dcb5e552c2ce04ede6331ba0c3a\
    c9e1dbd922c1e8bfa4f4abef1b9767dac15af41e3cd688cc4a22c83d1df64e4d8927d8643cefc964e1c5d4b95957271e\
    92853eea35aefb73e78b34caf3dee3371bd7dc42e99a1d1dd8ee43309590c48d86079fe2b5348092427570832213fcd0\
    804aed8cacec9623c823827bfff66b577db4a48f949951bb62d8abd305a495e09a99f4d5f496ec2aa2f9db8495b67566\
    b3d5a75c2ea2415d66c7809f2a4eaa775b83f6acee9360b36c34e829f77880e368b69769cfa4b2061c902117e84abec7\
    7ef37feb57e5020301000102820100076851233b8d1b1e24daae6489a9fdc5b0075f330c2c8034a9db7b2fb9dad6851e\
    9c329ef169de643e8428f1c74eecddade3eed2d8901a44b80ceb8da28b45f23222a061ef40cf89f00feffe22f67efc55\
    ca55dfb85d027e735dcc9040162b10bb97070ba312012b74905283cba10f8a2cc401ccbf7d53ac9f32affecaa9990ce8\
    d9b3a95d2b99ba6bb634eb7816919d5e2ba90ab494846b35e5ab1972ed1e73f5211cbbd7f96064bf16ec8c5db29cf89b\
    b65b97994193e44635b4a9da95c8833f63b3868d64b57969e4e1b8cfc11b43d6d99359eed6d6d74acdad204840fea094\
    0076e5b7dc42387621e0e1fd7d76ee36e13b4fdbd9d9f86a196e191a1d84f102818100f02e8f58961ac4e9d65b5bda6c\
    01779ba2ffdcdad1c4e723802e7f822aff7eb6fae54d97513a21456b3a56826c34e56cfb91d56c2ac6eacb117200776e\
    458c5c958866fc878fb518a0080f013d4b6b4d8f77395dcc8252a3987f2b779c83e699e7bea37fe4212b8c009115832e\
    dd7fae003662130c4c6abcbf888aa78c4ec00902818100ba5cea3dc6d01e8fa7a63c4733f7f32647184d22f9e9268aaa\
    8f901a2050a9277dead1506d138ce582e325241729cd2a27246839644f5a583d7befe0ab921a9731fcec59721529138a\
    c02eee5f19d7d9d3198fcac66f93d75c32014e321e705746cb4d5e992c847e26062a1734c7d61a068ce8ff125506dd9b\
    7f4b1a3050d7fd0281810092418800c5c71f49d5c26438a9b46b055748bf5070949abbbf7e911eced82e6d7672d3c0e5\
    31a4b90506cd4f365d2fa821b9386159db2f76e0f4aedc0b4646a6ca57f97ea57e192519ae4e94cea27281146fe17b00\
    e20b389bd034c3ed8754913bd196f67610ccd7c030990cfd28dc6b34ade922f846406917a929e5c546df210281800f8b\
    145656b0a0fbe645ad1d5b2e40ef5e5a9e845e479dd94ee46e665f6f9acc1a6a6d4ec1ea31842ae87afe899808ee8d19\
    324027279f2760e967565bb8f1d2ce6e83dfe9edede11d5f6e0a9f8fee3ad2aa7d1db27337e76c5f1750c84955a151dc\
    3ef5b6dcc9a823cfbbcef7adfb236c8c701a66130561924889a1038a9a9902818053457077c87f2ecbb7f8d4726f2bd4\
    dd8f20d1f2ffd0751d1c7418220084def1ec3441a5b0de3a0f90e13e3f23a164c694fe83d58ea2cbbe9af9d65f70224a\
    38f59986542487bc64992c3976082632e477cc0a34ad5504abcd28b71ba460a46c1f66336f3aa4ecf796452aa5ac0f6b\
    6c7b009a0b4732e694e30e9072daab4511";

const PKCS1_SHA256: &str = "\
    4ec6b96c26b2a0508d3e5fe2d3475b038634f7491f3ad8679163a50f7031c72efd6e93348831048e71c1b47892a27a5b\
    4c43c5d3cce256328211751306e7035ea391e9ffaf4f55e7ca16ca410f41476d14b112e77252b290d84a2dc53079a085\
    15bcdbda8642495f9a30f6e5e21e1f6c8d12210c3a8d3f69e41a568b9b9ebbd4309d1f8515e6c122e331e4f5f108426b\
    a4a7be6d902e21d752058b7fbd0192b6ec9b73e30f874266ad1a18bd19919d298b5a69896e03eaf33a700e294c0fb4cb\
    08ff60942eb74775572f0df1fc5f1409a92c1d29ed4dde45b50c66382e9d8703e89c37db7588fc765a934fec0d06de9a\
    5109f898876514e48aab94371c007145";
const PKCS1_SHA384: &str = "\
    2cb1eca900560733d108bc350a9e0d6babdeeb44301fd8451b8e7bc250a17474222f46eff22c6cac6e678a9ddcea2844\
    2904d2c45a42f33a5b0b2eddb4bfaec9f97571e5c70c89d5dcea9844abbb682bf578f20fb594e521d25f276214ce4ef3\
    706e5401e638857aa1934e8225256203db01b6befe1ccc59fab7ed6e70c82288ad263181e60152d32e3cd454b4ea2544\
    57760479c1f16811f25734a9563a081c5341faf547d16ba50c5a633d6c5bef8a8461d5350137ac42691c8eb3fa9236c4\
    1f9ad71c92a5ae44ef74d73ea472e7d07e1bbbeba314fd27415db86fad60c563d6d09537081773999e4d6bf4bcd34a3a\
    a1dad0762692f9cb1b197749af59748e";
const PKCS1_SHA512: &str = "\
    8ea551338af6f2e23b399bcd64e9716ee3d698010a4a0f149b10d962683ff3189d5143632d1fed3fd45f1035ab6656ce\
    ea6a0ba55a031c0ca68117239ec1be02fef69af5a504fbe368de7b39340bfed423c4e9b3b605025415db69298a7e6e70\
    6eaa0ee25a71b921fca090b5b008f97826c1c996bc5852bf9a51a65062df6b82b47cee36eb8a3126e716a00a59486e43\
    64ae3d1ed93fa7d9e85dc623c16ffe85c400426be4e4bf55a6007da7aa1c1a885132d9ff21b039e774998c8114140d8d\
    0448f03a2c1a7d08715e82eca940b84670218789a2b9e1143d7495b221b21e3e2f667fc7484d83850d68a1db5aaa42e1\
    a296ab0870ed2202fb765ccc8fb4361f";
const PSS_SHA256: &str = "\
    370e10c66a7c6f34f191b2fd832d63152d5f21c032ef3d87e57c904300473758f4b32f153cf2cc7c9d2ec67a26fc6976\
    3e831c777d65b870febd73bd853faadc927ba1853742510403b5a60454f0bdf418964eb4c6e577153e546b5cbce1eff9\
    092a558fb69fa0536fe695800add6cb16d6a5b25d60d467fa5e03190b57a3945978eb5f7410429001e3de5486071ac3c\
    266dd41ca47622b36a710c3c72e40eb7f5b8cf551a42f34a37ab73777439032fac28013448b7050b9c3f014f3db29821\
    407fdac7e2ec365bd920d9488685fadb6975585efade03cff37ae9b501c261e4327b51dc5d45014699744a4660c5acec\
    c7d67ab8c53bc73e3c52c75a2208f74e";
const PSS_SHA384: &str = "\
    3863c9b80ddb81c4b14611bee1ced548f39fc9ba0f1019c2495574f66420d4b1829474187c2e8766f1cc6ebd7273164d\
    735c542dc9bfffdc3a19a127ad2c205650027d262584c946b15d41b67e5fedb408318a0f4c326746725fc77341bf1ba8\
    b0c5a3f81f207cb99d39005a538442cb2f52cb1cb006464efa4d806129cfcf39b1d7876a0c5fe247b4184ef07b673e5e\
    692a5fd42efa21405e982cac52fe571f19268a5aff58bfb46e08e113eacbe983806029a6a9dbf8fab8a2bc6a4552c1eb\
    0ee430e1ca31e032913ad951dd3966b855df39f3a0ff39c3d90e1b0fd3324537a5c01e8f4b1b2000b16b82c88a62ee25\
    0ec33425771d7b02cb339a1fff4aa181";
const PSS_SHA512: &str = "\
    5991f90c7ecd34ec721eb6a760e8e467b4390729125ba8a36a4a4e6cdfe22b5834a89b0849f551521f576c657bec5c6e\
    bb448b8c5329437c3db6ce576ca0e0aced29be073cd273d23bef6bf6e740de9f2a6352aca0496dd9688a4cf7d9154607\
    3668d73a4ed438e4563e6b7e283a10c4d571335730b91490eaaa9ed20f52a6a8c752b18f7d6845a29a48d3700d9d99b5\
    87e787004156955f818feaf8781846e2568551cffd55b4eadcaf933f3deea5ef8108cf0f5e44fb24db652a1e2045f0e3\
    ed551087948e0b19c5b53acdbf7a7805f6e1479a1ad929f4e7399ad279489c7e7f157fa6d8672613130e09723949aa9f\
    9143b0caa640bde6a7a5ec295a45ee35";
/// RSA-PSS with SHA-256 and the largest salt (222 bytes), not the digest length TLS requires.
const PSS_SHA256_MAX_SALT: &str = "\
    44e0069ad1927b15bc06503617d0aa6fac04a5b16384c3d13ee7f4791f6fd404a9d6dcc181a5596cbb8cd672071089f8\
    192b7d7d20c5e3d665879931a1eae0a13b2cad95c7bbba5c1d053d449bc80281acbddeeb1bf94c4c92d6dcd8c814554f\
    b2963bf647941d95933d96979a37d94544f89e044ebd3aff98a88f7d8549c3ba406577b795af10dd1c005570372d9f26\
    a5bda348f4ba89e5e73a6ff2f8be79ae53a880637e8775adc4ce7f942acbc9431f66b7ca196ea3ffcac3b9ab8b9c03e2\
    8f9dd002a5c8b2233a9ddbd7b97041e308e532acecb3f346eb5a526c11e021c0b73f84b2ad5b6341a5b7fbedcfc14684\
    0afd0d9f32ea16f3271d436011f96bd1";

/// Every RSA scheme the provider offered before the move, with its signature algorithm id and vector.
const SCHEMES: [(SignatureScheme, &str); 6] = [
    (SignatureScheme::RSA_PKCS1_SHA256, PKCS1_SHA256),
    (SignatureScheme::RSA_PKCS1_SHA384, PKCS1_SHA384),
    (SignatureScheme::RSA_PKCS1_SHA512, PKCS1_SHA512),
    (SignatureScheme::RSA_PSS_SHA256, PSS_SHA256),
    (SignatureScheme::RSA_PSS_SHA384, PSS_SHA384),
    (SignatureScheme::RSA_PSS_SHA512, PSS_SHA512),
];

fn hex(text: &str) -> Vec<u8> {
    assert!(text.len().is_multiple_of(2), "odd hex length");
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).expect("hex digit"))
        .collect()
}

/// The provider's one verifier for `scheme`.
fn verifier(scheme: SignatureScheme) -> &'static dyn SignatureVerificationAlgorithm {
    let provider = rustls_rustcrypto::provider();
    let entries: Vec<_> = provider
        .signature_verification_algorithms
        .mapping
        .iter()
        .filter(|(s, _)| *s == scheme)
        .collect();
    assert_eq!(entries.len(), 1, "{scheme:?} mapped once");
    let algs = entries[0].1;
    assert_eq!(algs.len(), 1, "{scheme:?} has one verifier");
    algs[0]
}

fn verify(scheme: SignatureScheme, message: &[u8], signature: &[u8]) -> bool {
    verifier(scheme)
        .verify_signature(&hex(PUBLIC_KEY), message, signature)
        .is_ok()
}

#[test]
fn every_rsa_scheme_is_offered_with_its_algorithm_ids() {
    let expected = [
        (SignatureScheme::RSA_PKCS1_SHA256, alg_id::RSA_PKCS1_SHA256),
        (SignatureScheme::RSA_PKCS1_SHA384, alg_id::RSA_PKCS1_SHA384),
        (SignatureScheme::RSA_PKCS1_SHA512, alg_id::RSA_PKCS1_SHA512),
        (SignatureScheme::RSA_PSS_SHA256, alg_id::RSA_PSS_SHA256),
        (SignatureScheme::RSA_PSS_SHA384, alg_id::RSA_PSS_SHA384),
        (SignatureScheme::RSA_PSS_SHA512, alg_id::RSA_PSS_SHA512),
    ];
    for (scheme, signature_alg) in expected {
        let alg = verifier(scheme);
        assert_eq!(alg.public_key_alg_id(), alg_id::RSA_ENCRYPTION, "{scheme:?}");
        assert_eq!(alg.signature_alg_id(), signature_alg, "{scheme:?}");
        assert!(
            rustls_rustcrypto::provider()
                .signature_verification_algorithms
                .all
                .iter()
                .any(|a| a.signature_alg_id() == signature_alg),
            "{scheme:?} in the list of all algorithms"
        );
    }
}

#[test]
fn openssl_signatures_verify_for_every_scheme() {
    for (scheme, signature) in SCHEMES {
        assert!(verify(scheme, MESSAGE, &hex(signature)), "{scheme:?}");
    }
}

#[test]
fn a_tampered_signature_is_rejected() {
    for (scheme, signature) in SCHEMES {
        for byte in [0, 128, 255] {
            let mut bad = hex(signature);
            bad[byte] ^= 0x01;
            assert!(!verify(scheme, MESSAGE, &bad), "{scheme:?}, byte {byte} flipped");
        }
        let short = hex(signature);
        assert!(!verify(scheme, MESSAGE, &short[1..]), "{scheme:?}, one byte short");
        assert!(!verify(scheme, MESSAGE, &[]), "{scheme:?}, empty");
    }
}

#[test]
fn a_tampered_message_is_rejected() {
    for (scheme, signature) in SCHEMES {
        let mut bad = MESSAGE.to_vec();
        bad[0] ^= 0x01;
        assert!(!verify(scheme, &bad, &hex(signature)), "{scheme:?}, first byte flipped");
        assert!(!verify(scheme, &MESSAGE[..MESSAGE.len() - 1], &hex(signature)), "{scheme:?}, truncated");
    }
}

#[test]
fn a_signature_only_verifies_under_its_own_scheme() {
    for (signed_with, signature) in SCHEMES {
        for (scheme, _) in SCHEMES {
            if scheme != signed_with {
                assert!(
                    !verify(scheme, MESSAGE, &hex(signature)),
                    "{signed_with:?} signature accepted as {scheme:?}"
                );
            }
        }
    }
}

#[test]
fn another_public_key_is_rejected() {
    // The private key's own modulus with the last byte changed: a well-formed key of the same size.
    let mut key = hex(PUBLIC_KEY);
    let last_modulus_byte = key.len() - 6; // the DER ends with the exponent, `02 03 01 00 01`
    key[last_modulus_byte] ^= 0x02;
    for (scheme, signature) in SCHEMES {
        assert!(
            verifier(scheme).verify_signature(&key, MESSAGE, &hex(signature)).is_err(),
            "{scheme:?}"
        );
    }
    assert!(verifier(SignatureScheme::RSA_PSS_SHA256)
        .verify_signature(b"not a key", MESSAGE, &hex(PSS_SHA256))
        .is_err());
}

#[test]
fn pss_requires_the_digest_length_salt() {
    // TLS 1.3 (RFC 8446, 4.2.3) and the PSS algorithm ids fix the salt to the digest length; rsa 0.9
    // checked it as well. A valid PSS signature with another salt length is refused.
    assert!(!verify(SignatureScheme::RSA_PSS_SHA256, MESSAGE, &hex(PSS_SHA256_MAX_SALT)));
}

#[test]
fn rsa_keys_still_sign_every_scheme() {
    let der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(hex(PRIVATE_KEY)));
    let key = rustls_rustcrypto::sign::any_supported_type(&der).expect("an RSA PKCS#8 key loads");
    assert_eq!(key.algorithm(), rustls::SignatureAlgorithm::RSA);
    for (scheme, _) in SCHEMES {
        let signer = key.choose_scheme(&[scheme]).expect("the scheme is offered");
        assert_eq!(signer.scheme(), scheme);
        let signature = signer.sign(MESSAGE).expect("signing works");
        assert_eq!(signature.len(), 256, "{scheme:?}");
        assert!(verify(scheme, MESSAGE, &signature), "{scheme:?}: own signature verifies");
        assert!(!verify(scheme, b"another message", &signature), "{scheme:?}");
    }
    // The preference order is unchanged: PSS before PKCS#1, the longest digest first.
    let all: Vec<_> = SCHEMES.iter().map(|(s, _)| *s).collect();
    assert_eq!(key.choose_scheme(&all).expect("a scheme").scheme(), SignatureScheme::RSA_PSS_SHA512);
}
