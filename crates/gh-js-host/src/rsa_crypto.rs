//! 纯 Rust 受限 RSA 公钥加密实现（供 `lx.utils.crypto.rsaEncrypt` 使用，支持 PEM/DER SPKI 与 PKCS#1 v1.5 填充，零额外外部依赖，对齐 Doc 08 §11）。

use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine as _;
use rand::RngCore;

use crate::rsa_crypto_models::BigUint;

/// 解析 PEM/DER 格式的 RSA 公钥并执行 PKCS#1 v1.5 或无填充大整数模幂加密。
pub fn rsa_public_encrypt(plaintext: &[u8], pem_or_b64: &str, no_padding: bool) -> Result<Vec<u8>, String> {
    let der = decode_pem_or_b64(pem_or_b64)?;
    let (n_bytes, e_bytes) = parse_rsa_public_key_der(&der)?;
    let k = n_bytes.len();
    if k < 16 || k > 512 {
        return Err("unsupported RSA modulus size".into());
    }

    let em = if no_padding {
        if plaintext.len() > k {
            return Err("RSA plaintext exceeds modulus length".into());
        }
        let mut padded = vec![0u8; k - plaintext.len()];
        padded.extend_from_slice(plaintext);
        padded
    } else {
        // PKCS#1 v1.5 Type 2 填充：`0x00 || 0x02 || PS(>=8 non-zero CSPRNG bytes) || 0x00 || M`。
        if plaintext.len() + 11 > k {
            return Err("RSA plaintext exceeds PKCS#1 v1.5 limit".into());
        }
        let ps_len = k - plaintext.len() - 3;
        let mut em = Vec::with_capacity(k);
        em.push(0x00);
        em.push(0x02);
        let mut rng = rand::thread_rng();
        while em.len() < 2 + ps_len {
            let mut b = [0u8; 1];
            rng.fill_bytes(&mut b);
            if b[0] != 0 {
                em.push(b[0]);
            }
        }
        em.push(0x00);
        em.extend_from_slice(plaintext);
        em
    };

    let m = BigUint::from_be_bytes(&em);
    let e = BigUint::from_be_bytes(&e_bytes);
    let n = BigUint::from_be_bytes(&n_bytes);
    let c = m.modpow(&e, &n);
    Ok(c.to_be_bytes_padded(k))
}

/// 剥离 PEM 头尾并 Base64 解码为 DER 字节流。
fn decode_pem_or_b64(input: &str) -> Result<Vec<u8>, String> {
    let cleaned: String = input
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("-----"))
        .collect();
    BASE64_STD
        .decode(cleaned)
        .map_err(|e| format!("invalid RSA public key PEM/base64: {e}"))
}

/// 从 SubjectPublicKeyInfo（SPKI）或 PKCS#1 RSAPublicKey DER 中提取 `(modulus_bytes, exponent_bytes)`。
fn parse_rsa_public_key_der(der: &[u8]) -> Result<(Vec<u8>, Vec<u8>), String> {
    let (_, seq_body) = read_der_tlv(der, 0x30)?;
    // 若首元素为 SEQUENCE（AlgorithmIdentifier），说明是 SPKI 封装，继续解包内层 BIT STRING。
    if seq_body.first() == Some(&0x30) {
        let (alg_len, _) = read_der_tlv_with_total(seq_body, 0x30)?;
        let rest = &seq_body[alg_len..];
        let (_, bit_body) = read_der_tlv(rest, 0x03)?;
        if bit_body.is_empty() || bit_body[0] != 0 {
            return Err("invalid SPKI BIT STRING".into());
        }
        return parse_pkcs1_rsa_seq(&bit_body[1..]);
    }
    parse_pkcs1_rsa_seq(der)
}

/// 解析 PKCS#1 `SEQUENCE { INTEGER n, INTEGER e }`。
fn parse_pkcs1_rsa_seq(der: &[u8]) -> Result<(Vec<u8>, Vec<u8>), String> {
    let (_, body) = read_der_tlv(der, 0x30)?;
    let (n_total, n_val) = read_der_tlv_with_total(body, 0x02)?;
    let (_, e_val) = read_der_tlv_with_total(&body[n_total..], 0x02)?;
    let n_trimmed = strip_leading_zeros(n_val);
    let e_trimmed = strip_leading_zeros(e_val);
    if n_trimmed.is_empty() || e_trimmed.is_empty() {
        return Err("empty RSA modulus or exponent".into());
    }
    Ok((n_trimmed.to_vec(), e_trimmed.to_vec()))
}

/// 读取期望标签的 DER TLV 值切片。
fn read_der_tlv(data: &[u8], expected_tag: u8) -> Result<(usize, &[u8]), String> {
    let (total, val) = read_der_tlv_with_total(data, expected_tag)?;
    Ok((total, val))
}

/// 读取 DER TLV 并返回 `(总消费字节数, 值切片)`。
fn read_der_tlv_with_total(data: &[u8], expected_tag: u8) -> Result<(usize, &[u8]), String> {
    if data.len() < 2 || data[0] != expected_tag {
        return Err(format!("unexpected DER tag, expected 0x{expected_tag:02x}"));
    }
    let first_len = data[1] as usize;
    let (header_len, len) = if first_len < 0x80 {
        (2usize, first_len)
    } else {
        let count = first_len & 0x7f;
        if count == 0 || count > 4 || data.len() < 2 + count {
            return Err("invalid DER length".into());
        }
        let mut acc = 0usize;
        for &b in &data[2..2 + count] {
            acc = (acc << 8) | (b as usize);
        }
        (2 + count, acc)
    };
    if data.len() < header_len + len {
        return Err("truncated DER payload".into());
    }
    Ok((header_len + len, &data[header_len..header_len + len]))
}

/// 去除 ASN.1 INTEGER 正数前导 0x00 字节。
fn strip_leading_zeros(bytes: &[u8]) -> &[u8] {
    let first_nz = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len());
    &bytes[first_nz..]
}

impl BigUint {
    /// 从大端字节切片构造无符号大整数。
    fn from_be_bytes(bytes: &[u8]) -> Self {
        let mut limbs = Vec::new();
        for chunk in bytes.rchunks(4) {
            let mut val = 0u32;
            for &b in chunk {
                val = (val << 8) | (b as u32);
            }
            limbs.push(val);
        }
        let mut out = Self { limbs };
        out.trim();
        out
    }

    /// 导出固定宽度的大端字节向量（高位补零）。
    fn to_be_bytes_padded(&self, width: usize) -> Vec<u8> {
        let mut out = vec![0u8; width];
        for (i, &limb) in self.limbs.iter().enumerate() {
            let b = limb.to_be_bytes();
            for j in 0..4 {
                let byte_pos_from_end = i * 4 + (3 - j);
                if byte_pos_from_end < width {
                    out[width - 1 - byte_pos_from_end] = b[j];
                }
            }
        }
        out
    }

    /// 移除高位零 limb。
    fn trim(&mut self) {
        while self.limbs.last() == Some(&0) {
            self.limbs.pop();
        }
    }

    /// 比较两个无符号大整数大小。
    fn cmp_val(&self, other: &Self) -> std::cmp::Ordering {
        self.limbs.len().cmp(&other.limbs.len()).then_with(|| {
            for (a, b) in self.limbs.iter().rev().zip(other.limbs.iter().rev()) {
                let ord = a.cmp(b);
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
            }
            std::cmp::Ordering::Equal
        })
    }

    /// 执行 `self - other`（要求 `self >= other`）。
    fn sub_assign(&mut self, other: &Self) {
        let mut borrow: i64 = 0;
        for i in 0..self.limbs.len() {
            let a = self.limbs[i] as i64;
            let b = *other.limbs.get(i).unwrap_or(&0) as i64;
            let mut diff = a - b - borrow;
            if diff < 0 {
                diff += 1i64 << 32;
                borrow = 1;
            } else {
                borrow = 0;
            }
            self.limbs[i] = diff as u32;
        }
        self.trim();
    }

    /// 大整数乘法 `self * other`。
    fn mul(&self, other: &Self) -> Self {
        if self.limbs.is_empty() || other.limbs.is_empty() {
            return Self { limbs: Vec::new() };
        }
        let mut res = vec![0u32; self.limbs.len() + other.limbs.len()];
        for (i, &a) in self.limbs.iter().enumerate() {
            let mut carry: u64 = 0;
            for (j, &b) in other.limbs.iter().enumerate() {
                let prod = (a as u64) * (b as u64) + (res[i + j] as u64) + carry;
                res[i + j] = prod as u32;
                carry = prod >> 32;
            }
            res[i + other.limbs.len()] = carry as u32;
        }
        let mut out = Self { limbs: res };
        out.trim();
        out
    }

    /// 大整数取模 `self % modulus`（按位长除法）。
    fn rem(&self, modulus: &Self) -> Self {
        if modulus.limbs.is_empty() {
            return Self { limbs: Vec::new() };
        }
        let mut r = Self { limbs: Vec::new() };
        let total_bits = self.bit_len();
        for bit_idx in (0..total_bits).rev() {
            r.shl1(self.get_bit(bit_idx));
            if r.cmp_val(modulus) != std::cmp::Ordering::Less {
                r.sub_assign(modulus);
            }
        }
        r
    }

    /// 左移 1 位并写入最低位 `bit`。
    fn shl1(&mut self, bit: bool) {
        let mut carry = bit as u32;
        for limb in &mut self.limbs {
            let next_carry = *limb >> 31;
            *limb = (*limb << 1) | carry;
            carry = next_carry;
        }
        if carry != 0 {
            self.limbs.push(carry);
        }
    }

    /// 返回最高有效位长度。
    fn bit_len(&self) -> usize {
        let Some(&top) = self.limbs.last() else {
            return 0;
        };
        (self.limbs.len() - 1) * 32 + (32 - top.leading_zeros() as usize)
    }

    /// 读取第 `idx` 位（0 为最低位）。
    fn get_bit(&self, idx: usize) -> bool {
        let limb_idx = idx / 32;
        let bit_off = idx % 32;
        self.limbs
            .get(limb_idx)
            .is_some_and(|&w| ((w >> bit_off) & 1) != 0)
    }

    /// 平方-乘大整数模幂 `self^exp mod modulus`。
    fn modpow(&self, exp: &Self, modulus: &Self) -> Self {
        let mut result = Self { limbs: vec![1] };
        let mut base = self.rem(modulus);
        let bits = exp.bit_len();
        for i in 0..bits {
            if exp.get_bit(i) {
                result = result.mul(&base).rem(modulus);
            }
            base = base.mul(&base).rem(modulus);
        }
        result
    }
}
