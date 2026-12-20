//! Shared x86 KVM payload and bzImage helpers.

/// 16-bit real-mode code: `mov dx, 0x3f8; mov al, <byte>; out dx, al` per byte,
/// then `hlt`.
pub(crate) fn com1_payload(message: &[u8]) -> Vec<u8> {
    let mut code = Vec::new();
    for &byte in message {
        code.extend_from_slice(&[0xba, 0xf8, 0x03]); // mov dx, 0x03f8
        code.extend_from_slice(&[0xb0, byte]); // mov al, imm8
        code.push(0xee); // out dx, al
    }
    code.push(0xf4); // hlt
    code
}

/// 32-bit protected-mode variant: `mov edx, 0x3f8; mov al, <byte>; out dx, al`.
pub(crate) fn com1_payload32(message: &[u8]) -> Vec<u8> {
    let mut code = Vec::new();
    for &byte in message {
        code.extend_from_slice(&[0xba, 0xf8, 0x03, 0x00, 0x00]); // mov edx, 0x3f8
        code.extend_from_slice(&[0xb0, byte]); // mov al, imm8
        code.push(0xee); // out dx, al
    }
    code.push(0xf4); // hlt
    code
}

/// 32-bit protected-mode code that writes `message` to COM1 and then exits
/// through the debug port (the bzImage CLI path uses an in-kernel irqchip, so
/// HLT would park in the kernel).
pub(crate) fn com1_payload32_debug_exit(message: &[u8]) -> Vec<u8> {
    let mut code = com1_payload32(message);
    code.pop(); // drop hlt
    code.extend_from_slice(&[0xb0, 0x00, 0xe6, 0xf4]); // mov al, 0; out 0xf4, al
    code
}

pub(crate) fn put_u16(image: &mut [u8], offset: usize, value: u16) {
    image[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

pub(crate) fn put_u32(image: &mut [u8], offset: usize, value: u32) {
    image[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

pub(crate) fn synthetic_bzimage(protected: &[u8], init_size: u32) -> Vec<u8> {
    let setup_sects = 1usize;
    let setup_size = (setup_sects + 1) * 512;
    let mut image = vec![0u8; setup_size + protected.len()];
    image[0x1fe..0x200].copy_from_slice(&[0x55, 0xaa]);
    image[0x1f1] = setup_sects as u8;
    image[0x202..0x206].copy_from_slice(b"HdrS");
    put_u16(&mut image, 0x206, 0x020f);
    image[0x211] = 0x01;
    put_u32(&mut image, 0x214, 0x0010_0000);
    put_u32(&mut image, 0x22c, 0x37ff_ffff);
    put_u32(&mut image, 0x238, 2048);
    put_u32(&mut image, 0x260, init_size);
    image[setup_size..].copy_from_slice(protected);
    image
}

/// 32-bit protected-mode code that reads the vendor/device ID of 0000:01:00.0
/// through the legacy CF8/CFC config ports and prints `P` on a match, `F`
/// otherwise, then exits through the debug port.
pub(crate) fn pci_enum_payload(expected: u32) -> Vec<u8> {
    let mut code = Vec::new();
    code.push(0xb8); // mov eax, 0x80010000 (bus 1, dev 0, fn 0, reg 0)
    code.extend_from_slice(&0x8001_0000u32.to_le_bytes());
    code.extend_from_slice(&[0xba, 0xf8, 0x0c, 0x00, 0x00, 0xef]); // mov edx,0xcf8; out dx,eax
    code.extend_from_slice(&[0xba, 0xfc, 0x0c, 0x00, 0x00, 0xed]); // mov edx,0xcfc; in eax,dx
    code.push(0x3d); // cmp eax, expected vendor/device
    code.extend_from_slice(&expected.to_le_bytes());
    code.extend_from_slice(&[0xb0, b'F']); // mov al,'F'
    code.extend_from_slice(&[0x75, 0x02]); // jne +2 (skip mov al,'P')
    code.extend_from_slice(&[0xb0, b'P']); // mov al,'P'
    code.extend_from_slice(&[0xba, 0xf8, 0x03, 0x00, 0x00, 0xee]); // out COM1
    code.extend_from_slice(&[0xb0, 0x00, 0xe6, 0xf4]); // out 0xf4
    code
}

pub(crate) fn com1_payload_with_port_out(
    marker: &[u8],
    port: u16,
    value: u16,
    byte_access: bool,
) -> Vec<u8> {
    let mut code = Vec::new();
    for &byte in marker {
        code.extend_from_slice(&[0xba, 0xf8, 0x03]); // mov dx, 0x03f8
        code.extend_from_slice(&[0xb0, byte]); // mov al, imm8
        code.push(0xee); // out dx, al
    }
    code.extend_from_slice(&[0xba]); // mov dx, port
    code.extend_from_slice(&port.to_le_bytes());
    if byte_access {
        code.extend_from_slice(&[0xb0, value as u8]); // mov al, imm8
        code.push(0xee); // out dx, al
    } else {
        code.extend_from_slice(&[0xb8]); // mov ax, imm16
        code.extend_from_slice(&value.to_le_bytes());
        code.push(0xef); // out dx, ax
    }
    code.push(0xf4); // hlt
    code
}
