use rhetsim_kpu_k230_model_api::isa::*;

fn opcode_of(name: &str) -> u8 {
    INSTRUCTIONS
        .iter()
        .find(|d| d.mnemonic == name)
        .unwrap()
        .opcode
}

#[test]
fn table_is_consistent() {
    for def in INSTRUCTIONS {
        let total: u32 = 7 + def.fields.iter().map(|f| u32::from(f.width)).sum::<u32>();
        assert_eq!(total, u32::from(def.bits), "{} width", def.mnemonic);
        assert!(def.opcode < 128);
        assert!(def.fields.len() <= MAX_FIELDS, "{} fields", def.mnemonic);
    }
}

#[test]
fn decodes_addi_and_mmu_conf() {
    // ADDI x1, x0, 16 -> 0x0100008e; MMU_CONF rs=x0, depth=x1, id=0 -> 0x00001044
    let bytes = [0x8e, 0x00, 0x00, 0x01, 0x44, 0x10, 0x00, 0x00];
    let (insn, used) = decode(&bytes, 0).expect("addi");
    assert_eq!(used, 4);
    assert_eq!(insn.mnemonic(), "ADDI");
    assert_eq!(insn.value("rd"), Some(1));
    assert_eq!(insn.value("imm"), Some(16));
    let (insn, used) = decode(&bytes, 4).expect("mmu_conf");
    assert_eq!(used, 4);
    assert_eq!(insn.mnemonic(), "MMU_CONF");
    assert_eq!(insn.value("rstart"), Some(0));
    assert_eq!(insn.value("rdepth"), Some(1));
    assert_eq!(insn.value("mmu_id"), Some(0));
}

#[test]
fn opcode_values_match_the_compiler() {
    assert_eq!(opcode_of("ADDI"), 0x0e);
    assert_eq!(opcode_of("MMU_CONF"), 0x44);
    assert_eq!(opcode_of("L2_LOAD"), 0x4c);
    assert_eq!(opcode_of("END"), 0x03);
}

/// Pack `values` into the encoding of `def`, using the class selector for
/// the field that selects between classes sharing an opcode.
fn encode(def: &InsnDef, values: &[u32]) -> u32 {
    let selector_name = selector_field(def.opcode);
    let mut raw = u32::from(def.opcode);
    let mut shift = 7u32;
    for (index, field) in def.fields.iter().enumerate() {
        let mask = if field.width >= 32 {
            u32::MAX
        } else {
            (1u32 << field.width) - 1
        };
        let value = if Some(field.name) == selector_name {
            def.selector.expect("shared opcode needs a selector")
        } else {
            values[index] & mask
        };
        raw |= (value & mask) << shift;
        shift += u32::from(field.width);
    }
    assert_eq!(shift, u32::from(def.bits));
    raw
}

/// Every table entry must be reachable: encode a word from its own
/// definition and decode it back to the same class.
#[test]
fn every_instruction_round_trips() {
    for def in INSTRUCTIONS {
        let values: Vec<u32> = def
            .fields
            .iter()
            .enumerate()
            .map(|(index, field)| ((index as u32 + 1) << 1) & ((1u32 << field.width.min(31)) - 1))
            .collect();
        let raw = encode(def, &values);
        let bytes = raw.to_le_bytes();
        let (decoded, used) =
            decode(&bytes, 0).unwrap_or_else(|| panic!("{} does not decode", def.mnemonic));
        assert_eq!(
            used,
            if def.bits == 16 { 2 } else { 4 },
            "{} length",
            def.mnemonic
        );
        assert_eq!(
            decoded.def.mnemonic, def.mnemonic,
            "{} decoded as {} (selector {:?})",
            def.mnemonic, decoded.def.mnemonic, def.selector
        );
    }
}

/// Within one opcode, class selectors must be unique.
#[test]
fn selectors_are_unique_per_opcode() {
    for def in INSTRUCTIONS {
        if selector_field(def.opcode).is_none() {
            continue;
        }
        let mut seen = Vec::new();
        for other in INSTRUCTIONS.iter().filter(|d| d.opcode == def.opcode) {
            if let Some(selector) = other.selector {
                assert!(
                    !seen.contains(&selector),
                    "opcode {:#04x} reuses selector {selector}",
                    def.opcode
                );
                seen.push(selector);
            }
        }
    }
}
