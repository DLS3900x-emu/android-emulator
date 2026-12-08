//! End-to-end firmware tests: assemble real AArch64 payloads, boot them on the
//! default machine, and assert on UART output + exit codes.
//!
//! These exercise the entire pipeline: assembler -> CPU decoder/executor ->
//! memory bus -> PL011 UART / test finisher devices -> run loop.

use emu_cpu::asm::{cond, words_to_bytes, Asm};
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
