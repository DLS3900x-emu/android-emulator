//! End-to-end firmware tests: assemble real AArch64 payloads, boot them on the
//! default machine, and assert on UART output + exit codes.
//!
//! These exercise the entire pipeline: assembler -> CPU decoder/executor ->
//! memory bus -> PL011 UART / test finisher devices -> run loop.

use emu_cpu::asm::{cond, words_to_bytes, Asm};
use emu_cpu::bus::{Bus, MemSize};
use emu_cpu::sysreg;
use emu_core::ExitReason;
use emu_devices::default_machine;
use emu_loader::{load_elf64_aarch64, load_flat};

/// Assemble `a` and boot it at RAM_BASE until it exits or `max_steps` elapses.
fn boot_and_run(asm: &mut Asm, max_steps: u64) -> (emu_core::RunReport, Vec<u8>) {
    let (mut machine, handles) = default_machine(4 * 1024 * 1024);
    let words = std::mem::take(asm).build().expect("assembly failed");
    let bytes = words_to_bytes(&words);
    let img = load_flat(&mut machine.bus, &bytes, emu_core::memmap::RAM_BASE).unwrap();
    machine.cpu.pc = img.entry;
    // Firmware-style stack near the top of RAM.
    machine.cpu.sp = emu_core::memmap::RAM_BASE + 4 * 1024 * 1024 - 0x1000;
    let report = machine.run(max_steps);
    let out = handles.take_uart_output();
    (report, out)
}

/// Standard prologue: x9 = UART0 data register.
fn uart_base(a: &mut Asm) {
    a.movz(9, 0x0000, 0).movk(9, 0x0900, 16); // x9 = 0x0900_0000
}

/// Standard epilogue: write exit code 0 to the test finisher, then HLT.
fn finish_ok(a: &mut Asm) {
    a.movz(10, 0x0000, 0)
        .movk(10, 0x0010, 16) // x10 = 0x0010_0000 (finisher)
        .movz(11, 0, 0) // x11 = 0 (success)
        .str_w(11, 10, 0)
        .hlt(0);
}

#[test]
fn hello_uart() {
    let mut a = Asm::new();
    uart_base(&mut a);
    for c in b"Hello from emu!\n" {
        a.movz(10, *c as u32, 0).strb(10, 9, 0);
    }
    finish_ok(&mut a);

    let (report, out) = boot_and_run(&mut a, 100_000);
    assert_eq!(report.reason, ExitReason::Device { code: 0 });
    assert_eq!(out, b"Hello from emu!\n");
}

#[test]
fn fibonacci_stack_and_division() {
    // Iterative fib(10) = 55, then print the number as decimal via
    // UDIV/MSUB and a stack of digits (exercises branches, calls, SP ops).
    let mut a = Asm::new();
    a.movz(0, 10, 0) // x0 = n = 10
        .movz(1, 0, 0) // x1 = a = 0
        .movz(2, 1, 0); // x2 = b = 1
    a.label("floop")
        .cbz(0, "fdone")
        .add_reg(3, 1, 2) // t = a + b
        .mov_reg(1, 2) // a = b
        .mov_reg(2, 3) // b = t
        .sub_imm(0, 0, 1) // n--
        .b("floop");
    a.label("fdone").mov_reg(0, 1); // x0 = fib(10)

    uart_base(&mut a);
    a.movz(4, 0, 0); // digit count = 0
    a.label("digits")
        .movz(5, 10, 0)
        .udiv(6, 0, 5) // q = v / 10
        .msub(7, 6, 5, 0) // r = v - q*10
        .str_x_pre(7, 31, -16) // push r
        .add_imm(4, 4, 1)
        .mov_reg(0, 6) // v = q
        .cbnz(0, "digits");
    a.label("print")
        .cbz(4, "pend")
        .ldr_x_post(7, 31, 16) // pop digit
        .add_imm(7, 7, 48) // + '0'
        .strb(7, 9, 0)
        .sub_imm(4, 4, 1)
        .b("print");
    a.label("pend").movz(7, 10, 0).strb(7, 9, 0); // '\n'
    finish_ok(&mut a);

    let (report, out) = boot_and_run(&mut a, 1_000_000);
    assert_eq!(report.reason, ExitReason::Device { code: 0 });
    assert_eq!(out, b"55\n");
}

#[test]
fn recursive_calls() {
    // Recursive fib(8) = 21 via BL/RET and a real stack frame.
    let mut a = Asm::new();
    a.movz(0, 8, 0)
        .bl("fib")
        // print x0 as a single digit pair (21): tens and ones
        .movz(5, 10, 0)
        .udiv(6, 0, 5) // tens
        .msub(7, 6, 5, 0); // ones
    uart_base(&mut a);
    a.add_imm(6, 6, 48)
        .strb(6, 9, 0)
        .add_imm(7, 7, 48)
        .strb(7, 9, 0)
        .movz(7, 10, 0)
        .strb(7, 9, 0);
    finish_ok(&mut a);

    // fib(n): x0 = n; if n < 2 return n; else return fib(n-1)+fib(n-2)
    a.label("fib")
        .stp_pre(29, 30, 31, -32) // frame: save x29, x30
        .cmp_imm(0, 2)
        .b_cond(cond::GE, "fib_rec")
        .b("fib_out");
    a.label("fib_rec")
        .str_x_pre(0, 31, -16) // save n
        .sub_imm(0, 0, 1)
        .bl("fib") // fib(n-1)
        .ldr_x_post(1, 31, 16) // restore n into x1
        .str_x_pre(0, 31, -16) // save fib(n-1)
        .sub_imm(0, 1, 2)
        .bl("fib") // fib(n-2)
        .ldr_x_post(1, 31, 16) // fib(n-1)
        .add_reg(0, 0, 1);
    a.label("fib_out")
        .ldp_post(29, 30, 31, 32)
        .ret();

    let (report, out) = boot_and_run(&mut a, 10_000_000);
    assert_eq!(report.reason, ExitReason::Device { code: 0 });
    assert_eq!(out, b"21\n");
}

#[test]
fn brk_raises_exception() {
    let mut a = Asm::new();
    a.brk(0x42);
    let (report, _) = boot_and_run(&mut a, 1000);
    match report.reason {
        ExitReason::Exception(e) => {
            assert_eq!(e.class, emu_cpu::ec::BRK_A64);
            assert_eq!(e.iss, 0x42);
        }
        other => panic!("expected BRK exception, got {other:?}"),
    }
}

#[test]
fn sysreg_midr_is_readable() {
    let mut a = Asm::new();
    a.mrs(0, sysreg::keys::MIDR_EL1);
    uart_base(&mut a);
    // Print the low byte of MIDR (0xb1).
    a.strb(0, 9, 0);
    finish_ok(&mut a);

    let (report, out) = boot_and_run(&mut a, 1000);
    assert_eq!(report.reason, ExitReason::Device { code: 0 });
    assert_eq!(out, [0xb1]);
}

#[test]
fn flags_and_conditionals() {
    // if (10 > 7) print 'Y' else print 'N'  (via SUBS + B.cond)
    let mut a = Asm::new();
    uart_base(&mut a);
    a.movz(0, 10, 0)
        .movz(1, 7, 0)
        .cmp_reg(0, 1)
        .b_cond(cond::GT, "yes")
        .movz(2, b'N' as u32, 0)
        .strb(2, 9, 0)
        .b("done");
    a.label("yes")
        .movz(2, b'Y' as u32, 0)
        .strb(2, 9, 0);
    a.label("done");
    finish_ok(&mut a);

    let (report, out) = boot_and_run(&mut a, 1000);
    assert_eq!(report.reason, ExitReason::Device { code: 0 });
    assert_eq!(out, b"Y");
}

#[test]
fn cli_runs_payload_file() {
    use std::process::Command;

    // Build a tiny "hi + exit 7" payload on disk.
    let mut a = Asm::new();
    uart_base(&mut a);
    for c in b"hi" {
        a.movz(10, *c as u32, 0).strb(10, 9, 0);
    }
    a.movz(10, 0x0000, 0)
        .movk(10, 0x0010, 16)
        .movz(11, 7, 0) // exit code 7
        .str_w(11, 10, 0)
        .hlt(0);
    let bytes = words_to_bytes(&a.build().unwrap());

    let dir = std::env::temp_dir().join("emu_cli_test");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("payload.bin");
    std::fs::write(&path, &bytes).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_emu"))
        .args([
            "run",
            "--bin",
            path.to_str().unwrap(),
            "--base",
            "0x40000000",
            "--steps",
            "10000",
        ])
        .output()
        .expect("failed to run emu binary");
    assert!(out.status.success() == false); // exit code 7 != 0
    assert_eq!(out.status.code(), Some(7));
    assert_eq!(out.stdout, b"hi");
}

#[test]
fn elf_image_boots() {
    // Wrap the hello payload in an ELF64 header and boot it via the ELF loader.
    let mut a = Asm::new();
    uart_base(&mut a);
    for c in b"elf" {
        a.movz(10, *c as u32, 0).strb(10, 9, 0);
    }
    finish_ok(&mut a);
    let code = words_to_bytes(&a.build().unwrap());

    // Hand-build a minimal ELF64 ET_EXEC around the code.
    let vaddr = emu_core::memmap::RAM_BASE;
    let mut elf = vec![0u8; 64 + 56 + code.len()];
    elf[0..4].copy_from_slice(b"\x7fELF");
    elf[4] = 2;
    elf[5] = 1;
    elf[6] = 1;
    elf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    elf[18..20].copy_from_slice(&183u16.to_le_bytes()); // EM_AARCH64
    elf[20..24].copy_from_slice(&1u32.to_le_bytes());
    elf[24..32].copy_from_slice(&vaddr.to_le_bytes()); // e_entry
    elf[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
    elf[52..54].copy_from_slice(&64u16.to_le_bytes());
    elf[54..56].copy_from_slice(&56u16.to_le_bytes());
    elf[56..58].copy_from_slice(&1u16.to_le_bytes());
    let ph = 64;
    elf[ph..ph + 4].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
    elf[ph + 8..ph + 16].copy_from_slice(&((64 + 56) as u64).to_le_bytes());
    elf[ph + 16..ph + 24].copy_from_slice(&vaddr.to_le_bytes());
    elf[ph + 24..ph + 32].copy_from_slice(&vaddr.to_le_bytes());
    elf[ph + 32..ph + 40].copy_from_slice(&(code.len() as u64).to_le_bytes());
    elf[ph + 40..ph + 48].copy_from_slice(&(code.len() as u64).to_le_bytes());
    elf[ph + 48..ph + 52].copy_from_slice(&5u32.to_le_bytes());
    elf[ph + 52..ph + 56].copy_from_slice(&0x1000u32.to_le_bytes());
    elf[64 + 56..].copy_from_slice(&code);

    let (mut machine, handles) = default_machine(4 * 1024 * 1024);
    let img = load_elf64_aarch64(&mut machine.bus, &elf).unwrap();
    machine.cpu.pc = img.entry;
    let report = machine.run(100_000);
    assert_eq!(report.reason, ExitReason::Device { code: 0 });
    assert_eq!(handles.take_uart_output(), b"elf");
}

// ---------------------------------------------------------------------------
// M2: stage-1 address translation (MMU)
// ---------------------------------------------------------------------------

/// Boot `asm` on a fresh 4 MiB machine, letting the host plant page-table
/// entries `(phys_addr, descriptor)` before starting. Returns the finished
/// machine so tests can inspect raw memory / FAR / etc.
fn boot_and_run_with(
    asm: &mut Asm,
    max_steps: u64,
    tables: &[(u64, u64)],
) -> (emu_core::RunReport, emu_core::Machine, Vec<u8>) {
    let (mut machine, handles) = default_machine(4 * 1024 * 1024);
    for &(pa, desc) in tables {
        machine.bus.write(pa, MemSize::B8, desc).unwrap();
    }
    let words = std::mem::take(asm).build().expect("assembly failed");
    let bytes = words_to_bytes(&words);
    let img = load_flat(&mut machine.bus, &bytes, emu_core::memmap::RAM_BASE).unwrap();
    machine.cpu.pc = img.entry;
    machine.cpu.sp = emu_core::memmap::RAM_BASE + 4 * 1024 * 1024 - 0x1000;
    let report = machine.run(max_steps);
    let out = handles.take_uart_output();
    (report, machine, out)
}

/// Prologue: program TTBR0/TTBR1/TCR and set SCTLR_EL1.M = 1.
/// x0 is clobbered; leaves MMU on with 4 KiB granule, T0SZ = T1SZ = 25.
fn enable_mmu(a: &mut Asm, ttbr0: u32, ttbr1: Option<u32>) {
    a.movz(0, ttbr0, 16); // TTBR0_EL1 = ttbr0 << 16
    a.msr(sysreg::keys::TTBR0_EL1, 0);
    if let Some(t1) = ttbr1 {
        a.movz(0, t1, 16);
        a.msr(sysreg::keys::TTBR1_EL1, 0);
    }
    a.movz(0, 25, 0) // TCR = T0SZ=25 | T1SZ=25<<16 | TG1=4K (bits 31:30 = 10)
        .movk(0, 0x8019, 16);
    a.msr(sysreg::keys::TCR_EL1, 0);
    a.mrs(1, sysreg::keys::SCTLR_EL1);
    a.movz(2, 1, 0);
    a.orr_reg(1, 1, 2);
    a.msr(sysreg::keys::SCTLR_EL1, 1);
}

#[test]
fn mmu_enable_and_translate() {
    const TTBR0: u64 = emu_core::memmap::RAM_BASE as u64 + 0x30_0000; // 0x4030_0000
    const TTBR1: u64 = emu_core::memmap::RAM_BASE as u64 + 0x38_0000; // 0x4038_0000
    // High VA 0xFFFF_FFE0_0000_0000 lives in the TTBR1 regime (T1SZ = 25).
    const HIGH: u64 = 0xFFFF_FFE0_0000_0000;

    // Host-built tables: TTBR0 = 2 x 1 GiB identity blocks; the TTBR1 L1 entry
    // selected by HIGH = 1 GiB block at PA 0x4000_0000. 0x401 = AF | block.
    let l1_index_high = (HIGH >> 30) & 0x1FF;
    let tables = [
        (TTBR0, 0x0000_0000 | 0x401),
        (TTBR0 + 8, 0x4000_0000 | 0x401),
        (TTBR1 + l1_index_high * 8, 0x4000_0000 | 0x401),
    ];

    let mut a = Asm::new();
    enable_mmu(&mut a, 0x4030, Some(0x4038));
    // Store "mmu ok" through the high VA at offset 0x200 -> PA 0x4000_0200.
    a.movz(0, 0, 0).movk(0, 0xFFE0, 32).movk(0, 0xFFFF, 48); // x0 = HIGH
    for (i, c) in b"mmu ok".iter().enumerate() {
        a.movz(2, *c as u32, 0);
        a.strb(2, 0, 0x200 + i as u64);
    }
    // Read it back through the same mapping and print over UART.
    uart_base(&mut a); // x9 = UART0
    for i in 0..6u64 {
        a.ldrb(3, 0, 0x200 + i);
        a.strb(3, 9, 0);
    }
    finish_ok(&mut a);

    let (report, mut machine, out) = boot_and_run_with(&mut a, 100_000, &tables);
    assert_eq!(report.reason, ExitReason::Device { code: 0 });
    assert_eq!(out, b"mmu ok");
    // The bytes landed at PA 0x4000_2000 via the translated high VA.
    let mut got = [0u8; 6];
    for (i, g) in got.iter_mut().enumerate() {
        *g = machine
            .bus
            .read(emu_core::memmap::RAM_BASE as u64 + 0x200 + i as u64, MemSize::B1)
            .unwrap() as u8;
    }
    assert_eq!(&got, b"mmu ok");
}

#[test]
fn data_abort_on_unmapped_va() {
    const TTBR0: u64 = emu_core::memmap::RAM_BASE as u64 + 0x30_0000;

    // L1 table: entry 0 unmapped (VA 0x5000 faults), entry 1 identity-maps the
    // GiB holding code/stack so fetching keeps working with the MMU on.
    let tables = [(TTBR0, 0u64), (TTBR0 + 8, 0x4000_0000 | 0x401)];

    let mut a = Asm::new();
    enable_mmu(&mut a, 0x4030, None);
    // Instruction #10 (counting from 0): the faulting load.
    a.movz(3, 0x5000, 0);
    a.ldr_x(4, 3, 0);
    finish_ok(&mut a); // never reached

    let (report, mut machine, _) = boot_and_run_with(&mut a, 100_000, &tables);
    match report.reason {
        ExitReason::Exception(e) => {
            assert_eq!(e.class, emu_cpu::ec::DATA_ABORT_SAME_EL);
            // ISS = WnR(0) | DFSC = translation fault L1 (0b000101).
            assert_eq!(e.iss, 0b000101);
            assert_eq!(e.elr, emu_core::memmap::RAM_BASE as u64 + 10 * 4);
        }
        other => panic!("expected data abort, got {other:?}"),
    }
    // FAR_EL1 records the faulting virtual address.
    assert_eq!(machine.cpu.sysregs.read(sysreg::keys::FAR_EL1), 0x5000);
}

/// Boot contract used by `emu run --kernel`: the CPU enters with X0 pointing
/// at a flattened device tree. This payload verifies the FDT magic the way a
/// kernel would, printing "ok" or "bad".
#[test]
fn kernel_boot_contract_x0_dtb() {
    use emu_loader::dtb;
    let mem = 16 * 1024 * 1024u64;
    let (mut machine, handles) = default_machine(mem);
    // DTB at the middle of RAM, like the CLI kernel mode
    let dtb_pa = emu_core::memmap::RAM_BASE + mem / 2;
    let blob = dtb::build_virt_dtb(emu_core::memmap::RAM_BASE, mem, "console=ttyAMA0");
    load_flat(&mut machine.bus, &blob, dtb_pa).unwrap();

    let mut a = Asm::new();
    uart_base(&mut a);
    // w2 = first word of the DTB; FDT_MAGIC 0xd00dfeed (BE) loads as 0xedfe0dd0
    a.ldr_w(2, 0, 0);
    a.movz(3, 0x0dd0, 0).movk(3, 0xedfe, 16);
    a.cmp_reg(2, 3);
    a.b_cond(cond::NE, "bad");
    // success: "ok\n"
    a.movz(4, 'o' as u32, 0).strb(4, 9, 0);
    a.movz(4, 'k' as u32, 0).strb(4, 9, 0);
    a.movz(4, '\n' as u32, 0).strb(4, 9, 0);
    a.b("exit");
    a.label("bad");
    a.movz(4, 'X' as u32, 0).strb(4, 9, 0);
    a.movz(4, '\n' as u32, 0).strb(4, 9, 0);
    a.label("exit");
    finish_ok(&mut a);

    let words = std::mem::take(&mut a).build().expect("assembly failed");
    let bytes = words_to_bytes(&words);
    let img = load_flat(&mut machine.bus, &bytes, emu_core::memmap::RAM_BASE).unwrap();
    machine.cpu.pc = img.entry;
    machine.cpu.set_gpr(0, dtb_pa); // <- the kernel boot contract
    machine.cpu.sp = emu_core::memmap::RAM_BASE + mem - 0x1000;

    let report = machine.run(10_000);
    let out = handles.take_uart_output();
    assert_eq!(report.reason, ExitReason::Device { code: 0 }, "UART: {out:?}");
    assert_eq!(out, b"ok\n".to_vec(), "DTB magic handshake failed");
}

/// The full `--kernel` pipeline: Image header parsing, load at text_offset,
/// DTB placement and X0 — exactly what the CLI does.
#[test]
fn kernel_image_header_and_dtb_handoff() {
    use emu_loader::dtb;
    // Build a synthetic Linux Image: 64-byte header, payload right after it.
    // The file loads at RAM_BASE + text_offset and entry = load address, so
    // word 0 must branch over the header (a real Image does exactly this).
    let text_offset: u64 = 0x8_0000;
    let mut image = vec![0u8; 0x40 + 64 * 4];
    image[0x08..0x10].copy_from_slice(&text_offset.to_le_bytes());
    let size: u64 = (0x40 + 64 * 4) as u64;
    image[0x10..0x18].copy_from_slice(&size.to_le_bytes());
    image[0x38..0x3c].copy_from_slice(b"ARM\x64");
    // b to offset 0x40: 16 words ahead
    image[0x00..0x04].copy_from_slice(&0x1400_0010u32.to_le_bytes());

    // Payload: same DTB check as above (x0 = DTB on entry).
    let mut a = Asm::new();
    uart_base(&mut a);
    a.ldr_w(2, 0, 0);
    a.movz(3, 0x0dd0, 0).movk(3, 0xedfe, 16);
    a.cmp_reg(2, 3);
    a.b_cond(cond::NE, "bad");
    a.movz(4, 'K' as u32, 0).strb(4, 9, 0);
    a.b("exit");
    a.label("bad");
    a.movz(4, 'X' as u32, 0).strb(4, 9, 0);
    a.label("exit");
    finish_ok(&mut a);
    let words = std::mem::take(&mut a).build().expect("assembly failed");
    image[0x40..0x40 + words.len() * 4].copy_from_slice(&words_to_bytes(&words));

    // Run the CLI-equivalent boot sequence.
    let mem = 32 * 1024 * 1024u64;
    let (mut machine, handles) = default_machine(mem);
    let load = emu_core::memmap::RAM_BASE + text_offset;
    let img = load_flat(&mut machine.bus, &image, load).unwrap();
    let dtb_pa = emu_core::memmap::RAM_BASE + mem / 2;
    let blob = dtb::build_virt_dtb(emu_core::memmap::RAM_BASE, mem, "console=ttyAMA0");
    load_flat(&mut machine.bus, &blob, dtb_pa).unwrap();
    machine.cpu.set_gpr(0, dtb_pa);
    machine.cpu.set_gpr(1, 0);
    machine.cpu.set_gpr(2, 0);
    machine.cpu.set_gpr(3, 0);
    machine.cpu.pc = img.entry;
    machine.cpu.sp = emu_core::memmap::RAM_BASE + mem - 0x1000;

    let report = machine.run(10_000);
    let out = handles.take_uart_output();
    assert_eq!(report.reason, ExitReason::Device { code: 0 }, "UART: {out:?}");
    assert_eq!(out, b"K".to_vec(), "kernel-mode handshake failed");
}
