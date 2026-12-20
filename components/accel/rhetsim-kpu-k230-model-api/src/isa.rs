//! K230 KPU (GNNE) instruction encoding.
//!
//! Derived from `Nncase.Modules.K230.dll` 2.10.0, class
//! `InstructionOp` implementations of `ISerializeInst.Serialize`: each
//! instruction is a 16- or 32-bit little-endian word whose fields are
//! packed LSB-first in the order below (7-bit opcode first).
//! Pseudo instructions (`LoadImm`, `LoadDDrAddr`) are expanded by the
//! assembler before encoding and therefore never appear in a kmodel.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    GpReg,
    ShapeReg,
    Imm,
    Enum(&'static str),
}

#[derive(Debug, Clone, Copy)]
pub struct FieldDef {
    pub name: &'static str,
    pub width: u8,
    pub kind: FieldKind,
}

#[derive(Debug, Clone, Copy)]
pub struct InsnDef {
    pub mnemonic: &'static str,
    pub opcode: u8,
    pub bits: u8,
    pub fields: &'static [FieldDef],
    /// Expected value of the selector field when several classes share an opcode.
    pub selector: Option<u32>,
}

mod table;
pub use table::{selector_field, INSTRUCTIONS};

/// True when the opcode encodes a 16-bit instruction.
pub fn is_16bit(opcode: u8) -> bool {
    matches!(
        opcode,
        0x01 | 0x03 | 0x05 | 0x07 | 0x41 | 0x43 | 0x45 | 0x49 | 0x4b | 0x4d | 0x4f | 0x51
    )
}

/// Encode one instruction with the ISA table. Fields not given are zero
/// (the selector field falls back to the class selector). Returns `None`
/// for an unknown mnemonic.
pub fn encode(mnemonic: &str, fields: &[(&str, u32)]) -> Option<Vec<u8>> {
    let def = INSTRUCTIONS.iter().find(|d| d.mnemonic == mnemonic)?;
    let selector_name = selector_field(def.opcode);
    let mut raw = u32::from(def.opcode);
    let mut shift = 7u32;
    for field in def.fields {
        let provided = fields
            .iter()
            .find(|(name, _)| *name == field.name)
            .map(|(_, value)| *value);
        let value = match provided {
            Some(value) => value,
            None if Some(field.name) == selector_name => def.selector.unwrap_or(0),
            None => 0,
        };
        let mask = if field.width >= 32 {
            u32::MAX
        } else {
            (1u32 << field.width) - 1
        };
        raw |= (value & mask) << shift;
        shift += u32::from(field.width);
    }
    if def.bits == 16 {
        Some((raw as u16).to_le_bytes().to_vec())
    } else {
        Some(raw.to_le_bytes().to_vec())
    }
}

/// Maximum number of fields in any instruction (`PU_COMPUTE_CONF` has 9).
pub const MAX_FIELDS: usize = 16;

/// One decoded instruction: raw word, definition and field values.
#[derive(Debug, Clone, Copy)]
pub struct Decoded {
    pub def: &'static InsnDef,
    pub raw: u32,
    pub values: [u32; MAX_FIELDS],
    pub count: u8,
}

impl Decoded {
    pub fn value(&self, name: &str) -> Option<u32> {
        self.def
            .fields
            .iter()
            .take(self.count as usize)
            .position(|f| f.name == name)
            .map(|i| self.values[i])
    }

    pub fn mnemonic(&self) -> &'static str {
        self.def.mnemonic
    }
}

fn extract_fields(raw: u32, def: &'static InsnDef) -> Decoded {
    let mut values = [0u32; MAX_FIELDS];
    let mut shift = 7u32;
    let mut count = 0u8;
    for field in def.fields {
        let mask = if field.width >= 32 {
            u32::MAX
        } else {
            (1u32 << field.width) - 1
        };
        values[count as usize] = (raw >> shift) & mask;
        shift += u32::from(field.width);
        count += 1;
    }

    Decoded {
        def,
        raw,
        values,
        count,
    }
}

/// Decode the instruction at `bytes[offset..]`. Returns the decoded
/// instruction and the number of bytes consumed (2 or 4).
pub fn decode(bytes: &[u8], offset: usize) -> Option<(Decoded, usize)> {
    let half = u16::from_le_bytes([*bytes.get(offset)?, *bytes.get(offset + 1)?]);
    let opcode = (half & 0x7f) as u8;
    let (raw, bits) = if is_16bit(opcode) {
        (u32::from(half), 2usize)
    } else {
        let word = u32::from_le_bytes([
            *bytes.get(offset)?,
            *bytes.get(offset + 1)?,
            *bytes.get(offset + 2)?,
            *bytes.get(offset + 3)?,
        ]);
        (word, 4usize)
    };

    let candidates: Vec<&'static InsnDef> =
        INSTRUCTIONS.iter().filter(|d| d.opcode == opcode).collect();
    if candidates.is_empty() {
        return None;
    }
    let selector_name = selector_field(opcode);
    let selector_value = selector_name.and_then(|name| {
        let field = candidates[0].fields.iter().find(|f| f.name == name)?;
        let mut shift = 7u32;
        for f in candidates[0].fields {
            if f.name == field.name {
                let mask = if f.width >= 32 {
                    u32::MAX
                } else {
                    (1u32 << f.width) - 1
                };
                return Some((raw >> shift) & mask);
            }
            shift += u32::from(f.width);
        }
        None
    });
    let def = if candidates.len() == 1 {
        candidates[0]
    } else {
        candidates
            .iter()
            .copied()
            .find(|d| d.selector == selector_value)?
    };
    Some((extract_fields(raw, def), bits))
}
