//! Keys and authenticated encryption.

use ccm::aead::AeadInPlace;
use cipher::consts::{U1, U13, U16, U8};
use cipher::inout::InOut;
use cipher::{
    Block, BlockBackend, BlockCipher, BlockClosure, BlockEncrypt, BlockSizeUser, ParBlocksSizeUser,
};
use cmac::digest::core_api::CoreWrapper;
use cmac::digest::InnerInit;
use cmac::{CmacCore, Mac};

pub const NONCE_LEN: usize = 8;
pub const TAG_LEN: usize = 8;

/// AES-128, usually done by the hardware.
pub trait Aes128 {
    fn encrypt(&self, key: &[u8; 16], block: &mut [u8; 16]);
}

/// The secret shared by the keyboard and all of its dongles.
#[derive(Clone)]
pub struct Key([u8; 16]);

impl Key {
    /// Independent sessions for the two matrix senders. Legacy HID receivers
    /// must never interpret a matrix bitmap as a host report.
    pub fn matrix(&self, aes: &impl Aes128, right: bool) -> Self {
        Self(self.derive(aes, b'M', &[b"totem-matrix-v1", &[right as u8]]))
    }

    pub const fn new(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    /// Reads 32 hex digits. Meant for constants, bad input fails the build.
    pub const fn from_hex(text: &str) -> Self {
        let text = text.as_bytes();
        let mut key = [0; 16];
        let mut digits = 0;
        let mut i = 0;
        while i < text.len() {
            let value = match text[i] {
                c @ b'0'..=b'9' => c - b'0',
                c @ b'a'..=b'f' => c - b'a' + 10,
                c @ b'A'..=b'F' => c - b'A' + 10,
                b' ' | b'\r' | b'\n' => {
                    i += 1;
                    continue;
                }
                _ => panic!("the dongle key may only contain hex digits"),
            };
            assert!(digits < 32, "the dongle key has more than 32 hex digits");
            key[digits / 2] = key[digits / 2] << 4 | value;
            digits += 1;
            i += 1;
        }
        assert!(digits == 32, "the dongle key has less than 32 hex digits");
        Self(key)
    }

    /// AES-CMAC of the label and the parts. The label keeps the uses of the key apart.
    fn mac<'a, A: Aes128>(
        &self,
        aes: &'a A,
        label: u8,
        parts: &[&[u8]],
    ) -> CoreWrapper<CmacCore<Cipher<'a, A>>> {
        let mut mac = CoreWrapper::from_core(CmacCore::inner_init(Cipher { aes, key: self.0 }));
        Mac::update(&mut mac, &[label]);
        for part in parts {
            Mac::update(&mut mac, part);
        }
        mac
    }

    fn derive<A: Aes128>(&self, aes: &A, label: u8, parts: &[&[u8]]) -> [u8; 16] {
        self.mac(aes, label, parts).finalize().into_bytes().into()
    }

    /// Proves to the dongle that a Hello comes from somebody who knows the key.
    pub(crate) fn sign_hello<A: Aes128>(&self, aes: &A, nonce: &[u8; NONCE_LEN]) -> [u8; TAG_LEN] {
        let [tag @ .., _, _, _, _, _, _, _, _] = self.derive(aes, b'H', &[nonce]);
        tag
    }

    pub(crate) fn verify_hello<A: Aes128>(
        &self,
        aes: &A,
        nonce: &[u8; NONCE_LEN],
        tag: &[u8],
    ) -> bool {
        self.mac(aes, b'H', &[nonce])
            .verify_truncated_left(tag)
            .is_ok()
    }
}

/// On-air address. Derived from the key, so that keyboards with different keys
/// don't hear each other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Address {
    pub base: u32,
    pub prefix: u8,
}

impl Address {
    pub fn new<A: Aes128>(aes: &A, key: &Key) -> Self {
        let mut attempt = 0;
        loop {
            let [b0, b1, b2, b3, prefix, ..] = key.derive(aes, b'A', &[&[attempt]]);
            // These bytes look like noise or like the preamble to a receiver.
            if ![b0, b1, b2, b3, prefix]
                .iter()
                .any(|byte| matches!(byte, 0x00 | 0xff | 0x55 | 0xaa))
            {
                let base = u32::from_le_bytes([b0, b1, b2, b3]);
                return Self { base, prefix };
            }
            attempt += 1;
        }
    }
}

/// Protects the frames exchanged after one Hello and Welcome.
pub(crate) struct Session {
    key: [u8; 16],
    /// Tells the frames of different sessions apart.
    pub id: u8,
}

impl Session {
    pub fn new<A: Aes128>(
        aes: &A,
        key: &Key,
        keyboard: &[u8; NONCE_LEN],
        dongle: &[u8; NONCE_LEN],
    ) -> Self {
        Self {
            key: key.derive(aes, b'S', &[keyboard, dongle]),
            id: dongle[0],
        }
    }

    /// Encrypts everything between the header and the tag and fills in the tag.
    ///
    /// The first byte of the frame and the counter have to be unique within the session.
    pub fn seal<A: Aes128>(&self, aes: &A, counter: u32, frame: &mut [u8], header_len: usize) {
        let nonce = nonce(frame[0], counter);
        let (header, body, tag) = split(frame, header_len);
        // Can't fail, only bodies over 64 KiB are refused.
        if let Ok(value) = self
            .ccm(aes)
            .encrypt_in_place_detached(&nonce.into(), header, body)
        {
            tag.copy_from_slice(&value);
        }
    }

    /// Checks the tag and decrypts everything between the header and the tag.
    #[must_use]
    pub fn open<A: Aes128>(
        &self,
        aes: &A,
        counter: u32,
        frame: &mut [u8],
        header_len: usize,
    ) -> bool {
        let nonce = nonce(frame[0], counter);
        let (header, body, tag) = split(frame, header_len);
        self.ccm(aes)
            .decrypt_in_place_detached(&nonce.into(), header, body, (&*tag).into())
            .is_ok()
    }

    fn ccm<'a, A: Aes128>(&self, aes: &'a A) -> ccm::Ccm<Cipher<'a, A>, U8, U13> {
        Cipher { aes, key: self.key }.into()
    }
}

fn nonce(frame_type: u8, counter: u32) -> [u8; 13] {
    let mut nonce = [0; 13];
    nonce[0] = frame_type;
    nonce[1..5].copy_from_slice(&counter.to_le_bytes());
    nonce
}

fn split(frame: &mut [u8], header_len: usize) -> (&[u8], &mut [u8], &mut [u8]) {
    let (header, rest) = frame.split_at_mut(header_len);
    let (body, tag) = rest.split_at_mut(rest.len() - TAG_LEN);
    (header, body, tag)
}

/// Plugs [`Aes128`] into the RustCrypto implementations of CCM and CMAC.
struct Cipher<'a, A> {
    aes: &'a A,
    key: [u8; 16],
}

impl<A> Clone for Cipher<'_, A> {
    fn clone(&self) -> Self {
        Self { ..*self }
    }
}

impl<A> BlockSizeUser for Cipher<'_, A> {
    type BlockSize = U16;
}

impl<A> BlockCipher for Cipher<'_, A> {}

impl<A: Aes128> BlockEncrypt for Cipher<'_, A> {
    fn encrypt_with_backend(&self, f: impl BlockClosure<BlockSize = U16>) {
        f.call(&mut Backend(self));
    }
}

struct Backend<'a, 'b, A>(&'a Cipher<'b, A>);

impl<A> BlockSizeUser for Backend<'_, '_, A> {
    type BlockSize = U16;
}

impl<A> ParBlocksSizeUser for Backend<'_, '_, A> {
    type ParBlocksSize = U1;
}

impl<A: Aes128> BlockBackend for Backend<'_, '_, A> {
    fn proc_block(&mut self, mut block: InOut<'_, '_, Block<Self>>) {
        let mut data: [u8; 16] = block.clone_in().into();
        self.0.aes.encrypt(&self.0.key, &mut data);
        *block.get_out() = data.into();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cipher::KeyInit;

    struct Software;

    impl Aes128 for Software {
        fn encrypt(&self, key: &[u8; 16], block: &mut [u8; 16]) {
            aes::Aes128::new(key.into()).encrypt_block(block.into());
        }
    }

    fn hex<const N: usize>(text: &str) -> [u8; N] {
        let bytes: Vec<u8> = text
            .split_whitespace()
            .map(|byte| u8::from_str_radix(byte, 16).unwrap())
            .collect();
        bytes.try_into().unwrap()
    }

    /// RFC 4493, examples 2 and 3.
    #[test]
    fn mac_matches_the_standard() {
        let key = Key::from_hex("2b7e1516 28aed2a6 abf71588 09cf4f3c\n");
        let message: [u8; 40] = hex(
            "6b c1 be e2 2e 40 9f 96 e9 3d 7e 11 73 93 17 2a ae 2d 8a 57 1e 03 ac 9c 9e b7 6f ac 45 af 8e 51 \
             30 c8 1c 46 a3 5c e4 11",
        );
        assert_eq!(
            key.derive(&Software, message[0], &[&message[1..16]]),
            hex("07 0a 16 b4 6b 4d 41 44 f7 9b dd 9d d0 4a 28 7c")
        );
        assert_eq!(
            key.derive(&Software, message[0], &[&message[1..9], &message[9..]]),
            hex("df a6 67 47 de 9a e6 30 30 ca 32 61 14 97 c8 27")
        );
    }

    /// RFC 3610, packet vector 1.
    #[test]
    fn encryption_matches_the_standard() {
        let session = Session {
            key: hex("c0 c1 c2 c3 c4 c5 c6 c7 c8 c9 ca cb cc cd ce cf"),
            id: 0,
        };
        let nonce: [u8; 13] = hex("00 00 00 03 02 01 00 a0 a1 a2 a3 a4 a5");
        let header: [u8; 8] = hex("00 01 02 03 04 05 06 07");
        let mut body: [u8; 23] =
            hex("08 09 0a 0b 0c 0d 0e 0f 10 11 12 13 14 15 16 17 18 19 1a 1b 1c 1d 1e");
        let tag = session
            .ccm(&Software)
            .encrypt_in_place_detached(&nonce.into(), &header, &mut body)
            .unwrap();
        assert_eq!(
            body,
            hex("58 8c 97 9a 61 c6 63 d2 f0 66 d0 c2 c0 f9 89 80 6d 5f 6b 61 da c3 84")
        );
        assert_eq!(<[u8; 8]>::from(tag), hex("17 e8 d1 2c fd f9 26 e0"));
    }

    #[test]
    fn any_change_of_a_frame_is_detected() {
        let session = Session {
            key: [7; 16],
            id: 0,
        };
        let mut sealed = [1, 2, 3, 4, 5, 6, 7, 0, 0, 0, 0, 0, 0, 0, 0];
        session.seal(&Software, 9, &mut sealed, 3);
        assert_ne!(sealed[3..7], [4, 5, 6, 7]);

        let mut frame = sealed;
        assert!(session.open(&Software, 9, &mut frame, 3));
        assert_eq!(frame[..7], [1, 2, 3, 4, 5, 6, 7]);
        assert!(!session.open(&Software, 8, &mut sealed.clone(), 3));
        for bit in 0..sealed.len() * 8 {
            let mut frame = sealed;
            frame[bit / 8] ^= 1 << (bit % 8);
            assert!(!session.open(&Software, 9, &mut frame, 3), "bit {bit}");
        }
    }

    #[test]
    fn addresses_depend_on_the_key_and_suit_the_radio() {
        for i in 0..=255 {
            let address = Address::new(&Software, &Key::new([i; 16]));
            assert_eq!(address, Address::new(&Software, &Key::new([i; 16])));
            assert_ne!(address, Address::new(&Software, &Key::new([i ^ 1; 16])));
            let bytes = address.base.to_le_bytes();
            assert!(![0x00, 0xff, 0x55, 0xaa]
                .iter()
                .any(|byte| bytes.contains(byte) || address.prefix == *byte));
        }
    }
}
