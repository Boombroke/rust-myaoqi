//! Safe, bounded-depth pure-Rust Adobe AMF3 binary decoder for Aoqi Legend's
//! live Flash TCP `BinaryMsgReader` / `ExMsgCodec` wire protocol.
//!
//! Observed live server -> client TCP framing on Aoqi Legend Flash servers:
//! - Optional `<cross-domain-policy>...\0` XML handshake on connect.
//! - Binary frames: `[u32 big-endian payload_len][u8 flag][payload bytes]`:
//!   - `flag == 0x01`: uncompressed AMF3 value (`ByteArray.readObject()`)
//!   - `flag == 0x02` / `0x03` (or zlib magic `0x78`): zlib-compressed AMF3 value
//!   - raw `0x0a`: direct AMF3 Object without leading flag byte

use std::io::Read;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use flate2::read::ZlibDecoder;
use serde_json::{Map, Number, Value};

const MAX_AMF3_DEPTH: usize = 32;
const MAX_COLLECTION_LEN: usize = 8_192;
const MAX_DECOMPRESSED_BYTES: usize = 4 * 1024 * 1024;
const MAX_STRING_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone)]
struct TraitDef {
    class_name: String,
    is_dynamic: bool,
    is_externalizable: bool,
    members: Vec<String>,
}

struct Amf3Reader<'a> {
    data: &'a [u8],
    pos: usize,
    strings: Vec<String>,
    objects: Vec<Value>,
    traits: Vec<TraitDef>,
}

impl<'a> Amf3Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            strings: Vec::new(),
            objects: Vec::new(),
            traits: Vec::new(),
        }
    }

    fn read_u8(&mut self) -> Option<u8> {
        let b = *self.data.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    fn read_bytes(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(len)?;
        if end > self.data.len() {
            return None;
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Some(slice)
    }

    fn read_u32_be(&mut self) -> Option<u32> {
        let b = self.read_bytes(4)?;
        Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_i32_be(&mut self) -> Option<i32> {
        self.read_u32_be().map(|v| v as i32)
    }

    fn read_f64_be(&mut self) -> Option<f64> {
        let b = self.read_bytes(8)?;
        Some(f64::from_be_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    /// Reads an AMF3 variable-length unsigned 29-bit integer (U29).
    fn read_u29(&mut self) -> Option<u32> {
        let b0 = self.read_u8()? as u32;
        if b0 < 0x80 {
            return Some(b0);
        }
        let b1 = self.read_u8()? as u32;
        if b1 < 0x80 {
            return Some(((b0 & 0x7f) << 7) | b1);
        }
        let b2 = self.read_u8()? as u32;
        if b2 < 0x80 {
            return Some(((b0 & 0x7f) << 14) | ((b1 & 0x7f) << 7) | b2);
        }
        let b3 = self.read_u8()? as u32;
        Some(((b0 & 0x7f) << 22) | ((b1 & 0x7f) << 15) | ((b2 & 0x7f) << 8) | b3)
    }

    fn read_string(&mut self) -> Option<String> {
        let header = self.read_u29()?;
        if (header & 1) == 0 {
            let idx = (header >> 1) as usize;
            return self.strings.get(idx).cloned();
        }
        let byte_len = (header >> 1) as usize;
        if byte_len == 0 {
            return Some(String::new());
        }
        if byte_len > MAX_STRING_BYTES {
            return None;
        }
        let bytes = self.read_bytes(byte_len)?;
        let s = String::from_utf8_lossy(bytes).into_owned();
        if self.strings.len() < MAX_COLLECTION_LEN {
            self.strings.push(s.clone());
        }
        Some(s)
    }

    fn reserve_object_slot(&mut self) -> Option<usize> {
        if self.objects.len() >= MAX_COLLECTION_LEN {
            return None;
        }
        let idx = self.objects.len();
        self.objects.push(Value::Null);
        Some(idx)
    }

    fn read_value(&mut self, depth: usize) -> Option<Value> {
        if depth > MAX_AMF3_DEPTH {
            return None;
        }
        let marker = self.read_u8()?;
        match marker {
            // Undefined / Null
            0x00 | 0x01 => Some(Value::Null),
            // False / True
            0x02 => Some(Value::Bool(false)),
            0x03 => Some(Value::Bool(true)),
            // Integer (signed 29-bit)
            0x04 => {
                let raw = self.read_u29()?;
                let signed = if (raw & 0x1000_0000) != 0 {
                    (raw | 0xe000_0000) as i32
                } else {
                    raw as i32
                };
                Some(Value::Number(Number::from(signed)))
            }
            // Double
            0x05 => {
                let f = self.read_f64_be()?;
                Some(
                    Number::from_f64(f)
                        .map(Value::Number)
                        .unwrap_or(Value::Null),
                )
            }
            // String
            0x06 => self.read_string().map(Value::String),
            // XMLDoc / XML
            0x07 | 0x0b => {
                let header = self.read_u29()?;
                if (header & 1) == 0 {
                    let idx = (header >> 1) as usize;
                    return self.objects.get(idx).cloned();
                }
                let byte_len = (header >> 1) as usize;
                if byte_len > MAX_STRING_BYTES {
                    return None;
                }
                let bytes = self.read_bytes(byte_len)?;
                let val = Value::String(String::from_utf8_lossy(bytes).into_owned());
                if let Some(slot) = self.reserve_object_slot() {
                    self.objects[slot] = val.clone();
                }
                Some(val)
            }
            // Date (epoch milliseconds as IEEE-754 f64)
            0x08 => {
                let header = self.read_u29()?;
                if (header & 1) == 0 {
                    let idx = (header >> 1) as usize;
                    return self.objects.get(idx).cloned();
                }
                let ms = self.read_f64_be()?;
                let val = if ms.is_finite() {
                    Value::Number(Number::from(ms as i64))
                } else {
                    Value::Null
                };
                if let Some(slot) = self.reserve_object_slot() {
                    self.objects[slot] = val.clone();
                }
                Some(val)
            }
            // Array (dense + optional associative map)
            0x09 => self.read_array(depth + 1),
            // Object
            0x0a => self.read_object(depth + 1),
            // ByteArray
            0x0c => self.read_byte_array(),
            // Vector.<int> / Vector.<uint> / Vector.<Number> / Vector.<Object>
            0x0d => self.read_vector_int(),
            0x0e => self.read_vector_uint(),
            0x0f => self.read_vector_double(),
            0x10 => self.read_vector_object(depth + 1),
            // Dictionary
            0x11 => self.read_dictionary(depth + 1),
            _ => None,
        }
    }

    fn read_array(&mut self, depth: usize) -> Option<Value> {
        let header = self.read_u29()?;
        if (header & 1) == 0 {
            let idx = (header >> 1) as usize;
            return self.objects.get(idx).cloned();
        }
        let dense_len = (header >> 1) as usize;
        if dense_len > MAX_COLLECTION_LEN {
            return None;
        }
        let slot = self.reserve_object_slot();

        let mut assoc = Map::new();
        loop {
            let key = self.read_string()?;
            if key.is_empty() {
                break;
            }
            let val = self.read_value(depth)?;
            if assoc.len() < MAX_COLLECTION_LEN {
                assoc.insert(key, val);
            }
        }

        let mut dense = Vec::with_capacity(dense_len.min(256));
        for _ in 0..dense_len {
            dense.push(self.read_value(depth)?);
        }

        let result = if assoc.is_empty() {
            Value::Array(dense)
        } else {
            for (i, item) in dense.into_iter().enumerate() {
                assoc.insert(i.to_string(), item);
            }
            Value::Object(assoc)
        };

        if let Some(idx) = slot {
            self.objects[idx] = result.clone();
        }
        Some(result)
    }

    fn read_object(&mut self, depth: usize) -> Option<Value> {
        let header = self.read_u29()?;
        if (header & 1) == 0 {
            let idx = (header >> 1) as usize;
            return self.objects.get(idx).cloned();
        }

        let trait_def = if (header & 2) == 0 {
            let trait_idx = (header >> 2) as usize;
            self.traits.get(trait_idx)?.clone()
        } else {
            let is_externalizable = (header & 4) != 0;
            let is_dynamic = (header & 8) != 0;
            let member_count = (header >> 4) as usize;
            if member_count > MAX_COLLECTION_LEN {
                return None;
            }
            let class_name = self.read_string()?;
            let mut members = Vec::with_capacity(member_count.min(64));
            for _ in 0..member_count {
                members.push(self.read_string()?);
            }
            let def = TraitDef {
                class_name,
                is_dynamic,
                is_externalizable,
                members,
            };
            if self.traits.len() < MAX_COLLECTION_LEN {
                self.traits.push(def.clone());
            }
            def
        };

        let slot = self.reserve_object_slot();
        if trait_def.is_externalizable {
            // Custom IExternalizable payloads cannot be parsed generically without class schemas.
            return None;
        }

        let mut map = Map::new();
        if !trait_def.class_name.is_empty() {
            map.insert("_class".to_owned(), Value::String(trait_def.class_name));
        }
        for name in &trait_def.members {
            let val = self.read_value(depth)?;
            map.insert(name.clone(), val);
        }
        if trait_def.is_dynamic {
            loop {
                let key = self.read_string()?;
                if key.is_empty() {
                    break;
                }
                let val = self.read_value(depth)?;
                if map.len() < MAX_COLLECTION_LEN {
                    map.insert(key, val);
                }
            }
        }

        let result = Value::Object(map);
        if let Some(idx) = slot {
            self.objects[idx] = result.clone();
        }
        Some(result)
    }

    fn read_byte_array(&mut self) -> Option<Value> {
        let header = self.read_u29()?;
        if (header & 1) == 0 {
            let idx = (header >> 1) as usize;
            return self.objects.get(idx).cloned();
        }
        let byte_len = (header >> 1) as usize;
        if byte_len > MAX_STRING_BYTES {
            return None;
        }
        let bytes = self.read_bytes(byte_len)?;
        let val = if bytes.len() <= 256 && bytes.iter().all(|&b| b >= 0x20 && b < 0x7f) {
            Value::String(String::from_utf8_lossy(bytes).into_owned())
        } else if bytes.len() <= 2048 {
            Value::String(format!("base64:{}", BASE64_STANDARD.encode(bytes)))
        } else {
            Value::String(format!("<ByteArray {} bytes>", bytes.len()))
        };
        if let Some(slot) = self.reserve_object_slot() {
            self.objects[slot] = val.clone();
        }
        Some(val)
    }

    fn read_vector_int(&mut self) -> Option<Value> {
        let header = self.read_u29()?;
        if (header & 1) == 0 {
            return self.objects.get((header >> 1) as usize).cloned();
        }
        let count = (header >> 1) as usize;
        if count > MAX_COLLECTION_LEN {
            return None;
        }
        let _fixed = self.read_u8()?;
        let slot = self.reserve_object_slot();
        let mut out = Vec::with_capacity(count.min(256));
        for _ in 0..count {
            out.push(Value::Number(Number::from(self.read_i32_be()?)));
        }
        let val = Value::Array(out);
        if let Some(idx) = slot {
            self.objects[idx] = val.clone();
        }
        Some(val)
    }

    fn read_vector_uint(&mut self) -> Option<Value> {
        let header = self.read_u29()?;
        if (header & 1) == 0 {
            return self.objects.get((header >> 1) as usize).cloned();
        }
        let count = (header >> 1) as usize;
        if count > MAX_COLLECTION_LEN {
            return None;
        }
        let _fixed = self.read_u8()?;
        let slot = self.reserve_object_slot();
        let mut out = Vec::with_capacity(count.min(256));
        for _ in 0..count {
            out.push(Value::Number(Number::from(self.read_u32_be()?)));
        }
        let val = Value::Array(out);
        if let Some(idx) = slot {
            self.objects[idx] = val.clone();
        }
        Some(val)
    }

    fn read_vector_double(&mut self) -> Option<Value> {
        let header = self.read_u29()?;
        if (header & 1) == 0 {
            return self.objects.get((header >> 1) as usize).cloned();
        }
        let count = (header >> 1) as usize;
        if count > MAX_COLLECTION_LEN {
            return None;
        }
        let _fixed = self.read_u8()?;
        let slot = self.reserve_object_slot();
        let mut out = Vec::with_capacity(count.min(256));
        for _ in 0..count {
            let f = self.read_f64_be()?;
            out.push(Number::from_f64(f).map(Value::Number).unwrap_or(Value::Null));
        }
        let val = Value::Array(out);
        if let Some(idx) = slot {
            self.objects[idx] = val.clone();
        }
        Some(val)
    }

    fn read_vector_object(&mut self, depth: usize) -> Option<Value> {
        let header = self.read_u29()?;
        if (header & 1) == 0 {
            return self.objects.get((header >> 1) as usize).cloned();
        }
        let count = (header >> 1) as usize;
        if count > MAX_COLLECTION_LEN {
            return None;
        }
        let _fixed = self.read_u8()?;
        let _type_name = self.read_string()?;
        let slot = self.reserve_object_slot();
        let mut out = Vec::with_capacity(count.min(256));
        for _ in 0..count {
            out.push(self.read_value(depth)?);
        }
        let val = Value::Array(out);
        if let Some(idx) = slot {
            self.objects[idx] = val.clone();
        }
        Some(val)
    }

    fn read_dictionary(&mut self, depth: usize) -> Option<Value> {
        let header = self.read_u29()?;
        if (header & 1) == 0 {
            return self.objects.get((header >> 1) as usize).cloned();
        }
        let count = (header >> 1) as usize;
        if count > MAX_COLLECTION_LEN {
            return None;
        }
        let _weak_keys = self.read_u8()?;
        let slot = self.reserve_object_slot();
        let mut map = Map::new();
        for _ in 0..count {
            let k = self.read_value(depth)?;
            let v = self.read_value(depth)?;
            let key_str = match k {
                Value::String(s) => s,
                other => other.to_string(),
            };
            map.insert(key_str, v);
        }
        let val = Value::Object(map);
        if let Some(idx) = slot {
            self.objects[idx] = val.clone();
        }
        Some(val)
    }
}

/// Decodes a raw AMF3 byte slice into a `serde_json::Value`.
pub fn decode_amf3_value(bytes: &[u8]) -> Option<Value> {
    if bytes.is_empty() {
        return None;
    }
    let mut reader = Amf3Reader::new(bytes);
    reader.read_value(0)
}

fn try_zlib_decompress(compressed: &[u8]) -> Option<Vec<u8>> {
    let mut decoder = ZlibDecoder::new(compressed).take((MAX_DECOMPRESSED_BYTES + 1) as u64);
    let mut out = Vec::new();
    decoder.read_to_end(&mut out).ok()?;
    if out.len() > MAX_DECOMPRESSED_BYTES || out.is_empty() {
        return None;
    }
    Some(out)
}

/// Decodes the body of a 4-byte length-prefixed Aoqi binary TCP frame
/// (i.e. everything after the 4-byte big-endian length prefix).
pub fn decode_aoqi_binary_frame(payload: &[u8]) -> Option<Value> {
    if payload.is_empty() {
        return None;
    }

    // Standard Aoqi Flash BinaryMsgReader format: `[flag_byte][AMF3 or zlib(AMF3)]`.
    match payload[0] {
        // 0x01 = uncompressed AMF3 object (or zlib if second byte is 0x78)
        0x01 if payload.len() >= 2 => {
            if let Some(val) = decode_amf3_value(&payload[1..]) {
                return Some(val);
            }
            if payload[1] == 0x78 {
                if let Some(uncomp) = try_zlib_decompress(&payload[1..]) {
                    return decode_amf3_value(&uncomp);
                }
            }
        }
        // 0x02 / 0x03 = compressed flag (or alternative header)
        0x02 | 0x03 if payload.len() >= 2 => {
            if let Some(uncomp) = try_zlib_decompress(&payload[1..]) {
                if let Some(val) = decode_amf3_value(&uncomp) {
                    return Some(val);
                }
            }
            if let Some(val) = decode_amf3_value(&payload[1..]) {
                return Some(val);
            }
        }
        // Direct zlib stream without flag byte
        0x78 => {
            if let Some(uncomp) = try_zlib_decompress(payload) {
                if let Some(val) = decode_amf3_value(&uncomp) {
                    return Some(val);
                }
            }
        }
        // Direct AMF3 Object without flag byte
        0x0a => {
            if let Some(val) = decode_amf3_value(payload) {
                return Some(val);
            }
        }
        _ => {}
    }

    // Fallback: some binary frames carry a 2-byte action header before AMF3 or UTF-8 JSON.
    if payload.len() >= 3 {
        if let Some(val) = decode_amf3_value(&payload[2..]) {
            return Some(val);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use flate2::write::ZlibEncoder;
    use flate2::Compression;

    use super::*;

    fn encode_u29(mut v: u32, out: &mut Vec<u8>) {
        v &= 0x1fff_ffff;
        if v < 0x80 {
            out.push(v as u8);
        } else if v < 0x4000 {
            out.push(((v >> 7) | 0x80) as u8);
            out.push((v & 0x7f) as u8);
        } else if v < 0x0020_0000 {
            out.push(((v >> 14) | 0x80) as u8);
            out.push((((v >> 7) & 0x7f) | 0x80) as u8);
            out.push((v & 0x7f) as u8);
        } else {
            out.push(((v >> 22) | 0x80) as u8);
            out.push((((v >> 15) & 0x7f) | 0x80) as u8);
            out.push((((v >> 8) & 0x7f) | 0x80) as u8);
            out.push((v & 0xff) as u8);
        }
    }

    fn push_amf3_str(s: &str, out: &mut Vec<u8>) {
        encode_u29(((s.len() as u32) << 1) | 1, out);
        out.extend_from_slice(s.as_bytes());
    }

    fn build_sample_aoqi_amf3_object() -> Vec<u8> {
        // Mirrors exact observed live server frame format:
        // [0x01][0x0a][0x23 (2 sealed fields, inline traits)][0x01 (empty class name)]
        //   "_cmd" -> "6_0", "ok" -> true
        let mut buf = vec![0x01, 0x0a, 0x23, 0x01];
        push_amf3_str("_cmd", &mut buf);
        push_amf3_str("ok", &mut buf);
        // field 0 value: String "6_0"
        buf.push(0x06);
        push_amf3_str("6_0", &mut buf);
        // field 1 value: Bool true
        buf.push(0x03);
        buf
    }

    #[test]
    fn decodes_live_aoqi_sealed_amf3_object_frame() {
        let payload = build_sample_aoqi_amf3_object();
        // Verify leading bytes match live wire capture `01 0a 23 01 09 5f 63 6d`!
        assert_eq!(
            &payload[..8],
            &[0x01, 0x0a, 0x23, 0x01, 0x09, 0x5f, 0x63, 0x6d]
        );
        let decoded = decode_aoqi_binary_frame(&payload).expect("should decode AMF3 object");
        assert_eq!(decoded["_cmd"], "6_0");
        assert_eq!(decoded["ok"], true);
    }

    #[test]
    fn decodes_zlib_compressed_amf3_dynamic_object_with_numbers_and_array() {
        // Dynamic anonymous object (header = 0x0b), className = "" (0x01)
        let mut amf = vec![0x0a, 0x0b, 0x01];
        push_amf3_str("_cmd", &mut amf);
        amf.push(0x06);
        push_amf3_str("1019_1_0", &mut amf);
        push_amf3_str("win", &mut amf);
        amf.push(0x04);
        encode_u29(1, &mut amf);
        push_amf3_str("scores", &mut amf);
        amf.push(0x09); // Array
        encode_u29((2 << 1) | 1, &mut amf); // dense len = 2
        amf.push(0x01); // empty assoc terminator
        amf.push(0x04);
        encode_u29(100, &mut amf);
        amf.push(0x04);
        encode_u29(250, &mut amf);
        amf.push(0x01); // end dynamic fields

        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&amf).unwrap();
        let mut framed = vec![0x02];
        framed.extend_from_slice(&enc.finish().unwrap());

        let decoded = decode_aoqi_binary_frame(&framed).expect("should decode zlib AMF3");
        assert_eq!(decoded["_cmd"], "1019_1_0");
        assert_eq!(decoded["win"], 1);
        assert_eq!(decoded["scores"][0], 100);
        assert_eq!(decoded["scores"][1], 250);
    }

    #[test]
    fn rejects_truncated_or_garbage_frames_safely_without_panicking() {
        assert!(decode_aoqi_binary_frame(&[]).is_none());
        assert!(decode_aoqi_binary_frame(&[0x01, 0x0a, 0xff, 0xff]).is_none());
        assert!(decode_aoqi_binary_frame(&[0x02, 0x78, 0x9c, 0x00, 0x01]).is_none());
    }
}
