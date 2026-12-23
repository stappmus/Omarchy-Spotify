//! Pure-Rust implementation of the Shannon stream cipher and MAC used by
//! Spotify's Access Point framing protocol (zero unsafe code).

use std::io;

const N: usize = 16;
const FOLD: usize = N;
const INITKONST: u32 = 0x6996_c53a;
const KEYP: usize = 13;

#[derive(Clone)]
pub struct Shannon {
    r: [u32; N],
    crc: [u32; N],
    init_r: [u32; N],
    konst: u32,
    sbuf: u32,
    mbuf: u32,
    nbuf: usize,
}

#[inline]
fn sbox1(mut w: u32) -> u32 {
    w ^= w.rotate_left(5) | w.rotate_left(7);
    w ^= w.rotate_left(19) | w.rotate_left(22);
    w
}

#[inline]
fn sbox2(mut w: u32) -> u32 {
    w ^= w.rotate_left(7) | w.rotate_left(22);
    w ^= w.rotate_left(5) | w.rotate_left(19);
    w
}

impl Shannon {
    pub fn new(key: &[u8]) -> Self {
        let mut c = Self {
            r: [0u32; N],
            crc: [0u32; N],
            init_r: [0u32; N],
            konst: INITKONST,
            sbuf: 0,
            mbuf: 0,
            nbuf: 0,
        };
        c.r[0] = 1;
        c.r[1] = 1;
        for i in 2..N {
            c.r[i] = c.r[i - 1].wrapping_add(c.r[i - 2]);
        }
        c.load_key(key);
        c.konst = c.r[0];
        c.init_r = c.r;
        c
    }

    fn cycle(&mut self) {
        let mut t = self.r[12] ^ self.r[13] ^ self.konst;
        t = sbox1(t) ^ self.r[0].rotate_left(1);
        for i in 1..N {
            self.r[i - 1] = self.r[i];
        }
        self.r[N - 1] = t;
        t = sbox2(self.r[2] ^ self.r[15]);
        self.r[0] ^= t;
        self.sbuf = t ^ self.r[8] ^ self.r[12];
    }

    fn diffuse(&mut self) {
        for _ in 0..FOLD {
            self.cycle();
        }
    }

    fn load_key(&mut self, key: &[u8]) {
        for chunk in key.chunks(4) {
            let mut word = [0u8; 4];
            word[..chunk.len()].copy_from_slice(chunk);
            self.r[KEYP] ^= u32::from_le_bytes(word);
            self.cycle();
        }
        self.r[KEYP] ^= key.len() as u32;
        self.cycle();
        self.crc = self.r;
        self.diffuse();
        for i in 0..N {
            self.r[i] ^= self.crc[i];
        }
    }

    pub fn nonce(&mut self, nonce: &[u8]) {
        self.r = self.init_r;
        self.konst = INITKONST;
        self.load_key(nonce);
        self.konst = self.r[0];
        self.nbuf = 0;
    }

    pub fn nonce_u32(&mut self, n: u32) {
        self.nonce(&n.to_be_bytes());
    }

    #[inline]
    fn crc_func(&mut self, i: u32) {
        let t = self.crc[0] ^ self.crc[2] ^ self.crc[15] ^ i;
        for j in 1..N {
            self.crc[j - 1] = self.crc[j];
        }
        self.crc[N - 1] = t;
    }

    #[inline]
    fn mac_func(&mut self, i: u32) {
        self.crc_func(i);
        self.r[KEYP] ^= i;
    }

    fn process<F, G>(&mut self, buf: &mut [u8], full_word: F, partial: G)
    where
        F: Fn(&mut Self, &mut u32),
        G: Fn(&mut Self, &mut u8),
    {
        let mut idx = 0;
        if self.nbuf != 0 {
            while self.nbuf > 0 {
                if idx < buf.len() {
                    partial(self, &mut buf[idx]);
                    idx += 1;
                    self.nbuf -= 8;
                } else {
                    return;
                }
            }
            let m = self.mbuf;
            self.mac_func(m);
        }

        let rest = &mut buf[idx..];
        let (whole, extra) = rest.as_chunks_mut::<4>();
        for chunk in whole {
            self.cycle();
            let mut word = u32::from_le_bytes(*chunk);
            full_word(self, &mut word);
            *chunk = word.to_le_bytes();
        }

        if !extra.is_empty() {
            self.cycle();
            self.mbuf = 0;
            self.nbuf = 32;
            for b in extra {
                partial(self, b);
                self.nbuf -= 8;
            }
        }
    }

    pub fn encrypt(&mut self, buf: &mut [u8]) {
        self.process(
            buf,
            |ctx, word| {
                ctx.mac_func(*word);
                *word ^= ctx.sbuf;
            },
            |ctx, b| {
                ctx.mbuf ^= u32::from(*b) << (32 - ctx.nbuf);
                *b ^= ((ctx.sbuf >> (32 - ctx.nbuf)) & 0xff) as u8;
            },
        );
    }

    pub fn decrypt(&mut self, buf: &mut [u8]) {
        self.process(
            buf,
            |ctx, word| {
                *word ^= ctx.sbuf;
                ctx.mac_func(*word);
            },
            |ctx, b| {
                *b ^= ((ctx.sbuf >> (32 - ctx.nbuf)) & 0xff) as u8;
                ctx.mbuf ^= u32::from(*b) << (32 - ctx.nbuf);
            },
        );
    }

    pub fn finish(&mut self, out: &mut [u8]) {
        if self.nbuf != 0 {
            let m = self.mbuf;
            self.mac_func(m);
        }
        self.cycle();
        self.r[KEYP] ^= INITKONST ^ ((self.nbuf as u32) << 3);
        self.nbuf = 0;
        for i in 0..N {
            self.r[i] ^= self.crc[i];
        }
        self.diffuse();
        for chunk in out.chunks_mut(4) {
            self.cycle();
            let bytes = self.sbuf.to_le_bytes();
            chunk.copy_from_slice(&bytes[..chunk.len()]);
        }
    }

    pub fn check_mac(&mut self, expected: &[u8]) -> io::Result<()> {
        let mut actual = vec![0u8; expected.len()];
        self.finish(&mut actual);
        // Constant-time comparison to avoid MAC timing leaks.
        let mut diff = 0u8;
        for (&a, &b) in actual.iter().zip(expected.iter()) {
            diff |= a ^ b;
        }
        if actual.len() == expected.len() && diff == 0 {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Shannon MAC mismatch",
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shannon_split_header_payload_round_trip() {
        let key = b"0123456789abcdef0123456789abcdef";
        let mut enc = Shannon::new(key);
        let mut dec = Shannon::new(key);

        for nonce in 0..5u32 {
            let mut packet = vec![0xab, 0x00, 0x09];
            packet.extend_from_slice(b"hello ap!");
            let original = packet.clone();

            enc.nonce_u32(nonce);
            enc.encrypt(&mut packet);
            let mut mac = [0u8; 4];
            enc.finish(&mut mac);

            // Receiver decrypts 3-byte header separately from payload, just like AP framing.
            let mut hdr = [packet[0], packet[1], packet[2]];
            let mut body = packet[3..].to_vec();
            dec.nonce_u32(nonce);
            dec.decrypt(&mut hdr);
            dec.decrypt(&mut body);
            dec.check_mac(&mac).expect("MAC must match");

            let mut recovered = hdr.to_vec();
            recovered.extend_from_slice(&body);
            assert_eq!(recovered, original);
        }
    }

    #[test]
    fn shannon_detects_tampered_mac() {
        let key = b"test key 1234567";
        let mut enc = Shannon::new(key);
        let mut buf = b"spotify packet payload".to_vec();
        enc.nonce_u32(7);
        enc.encrypt(&mut buf);
        let mut mac = [0u8; 4];
        enc.finish(&mut mac);
        mac[0] ^= 0x01;

        let mut dec = Shannon::new(key);
        dec.nonce_u32(7);
        dec.decrypt(&mut buf);
        assert!(dec.check_mac(&mac).is_err());
    }
}
