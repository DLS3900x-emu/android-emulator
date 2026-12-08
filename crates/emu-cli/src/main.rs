//! emu — command line front end for the emulator.
//!
//! ```text
//! emu run --elf <file> [--mem 256M] [--steps N] [--quiet]
//! emu run --bin <file> --base 0x40000000 [--mem 64M] [--steps N]
//! emu info
//! ```
#![forbid(unsafe_code)]

use emu_core::{memmap, ExitReason, RunReport};
use emu_devices::default_machine;
use emu_loader::{load_elf64_aarch64, load_flat};
use std::process::ExitCode;

const VERSION: &str = env!("CARGO_PKG_VERSION");

struct RunArgs {
    elf: Option<String>,
    bin: Option<String>,
    kernel: Option<String>,
    append: Option<String>,
    base: u64,
    mem: u64,
    steps: u64,
    quiet: bool,
}

fn print_usage() {
    println!(
        "emu {VERSION} — AArch64 Android emulator engine (pure Rust)

USAGE:
    emu run --elf <file> [--mem <size>] [--steps <n>] [--quiet]
    emu run --bin <file> [--base <addr>] [--mem <size>] [--steps <n>] [--quiet]
    emu run --kernel <Image> [--append \"cmdline\"] [--mem <size>] [--steps <n>]
    emu ui [--port <port>] [--width <px>] [--height <px>]
    emu info

OPTIONS:
    --elf <file>     Load an ELF64 AArch64 executable
    --bin <file>     Load a flat binary at --base
    --kernel <Image> Boot an AArch64 Linux Image; X0 = generated device tree
    --append <str>   Kernel command line (bootargs)
    --base <addr>    Flat binary load address (default 0x{:x})
    --mem <size>     RAM size, e.g. 64M, 512K, 1G (default 256M)
    --steps <n>      Maximum instructions to execute (default unlimited)
    --quiet          Do not stream UART output
    --help           Show this help",
        memmap::RAM_BASE
    );
}

fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim();
    let (num, mult) = match s.chars().last() {
        Some('K') | Some('k') => (&s[..s.len() - 1], 1024u64),
        Some('M') | Some('m') => (&s[..s.len() - 1], 1024 * 1024),
        Some('G') | Some('g') => (&s[..s.len() - 1], 1024 * 1024 * 1024),
        _ => (s, 1),
    };
    let num = if num.starts_with("0x") || num.starts_with("0X") {
        u64::from_str_radix(&num[2..], 16).ok()?
    } else {
        num.parse::<u64>().ok()?
    };
    Some(num * mult)
}

fn parse_u64(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.starts_with("0x") || s.starts_with("0X") {
        u64::from_str_radix(&s[2..], 16).ok()
    } else {
        s.parse::<u64>().ok()
    }
}

fn parse_args() -> Result<Option<RunArgs>, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        print_usage();
        return Ok(None);
    }
    match args[0].as_str() {
        "info" => {
            let (machine, _h) = default_machine(256 * 1024 * 1024);
            println!("emu {VERSION}");
            println!("engine: AArch64 interpreter (pure Rust, zero dependencies)");
            println!("guest:  AArch64, EL1, MMU off (flat physical addressing)");
            println!("\ndefault memory map (RAM sized by --mem):\n");
            print!("{}", machine.bus.describe());
            Ok(None)
        }
        "ui" => {
            let mut port: u16 = 8080;
            let mut w: u32 = 640;
            let mut h: u32 = 360;
            let mut bin: Option<String> = None;
            let mut elf: Option<String> = None;
            let mut base = memmap::RAM_BASE;
            let mut mem = 256 * 1024 * 1024u64;
            let mut i = 1;
            while i < args.len() {
                let take = |i: &mut usize| -> Result<String, String> {
                    *i += 1;
                    Ok(args.get(*i).ok_or("missing value")?.clone())
                };
                match args[i].as_str() {
                    "--port" => {
                        port = take(&mut i)?.parse().map_err(|_| "bad --port")?;
                    }
                    "--width" => {
                        w = take(&mut i)?.parse().map_err(|_| "bad --width")?;
                    }
                    "--height" => {
                        h = take(&mut i)?.parse().map_err(|_| "bad --height")?;
                    }
                    "--bin" => bin = Some(take(&mut i)?),
                    "--elf" => elf = Some(take(&mut i)?),
                    "--base" => {
                        base = u64::from_str_radix(
                            take(&mut i)?.trim_start_matches("0x"),
                            16,
                        )
                        .map_err(|_| "bad --base")?;
                    }
                    "--mem" => mem = parse_size(&take(&mut i)?).ok_or("bad --mem")?,
                    other => return Err(format!("unknown ui option '{other}'")),
                }
                i += 1;
            }
            run_ui(port, w, h, bin, elf, base, mem);
        }
        "run" => {
            let mut r = RunArgs {
                elf: None,
                bin: None,
                kernel: None,
                append: None,
                base: memmap::RAM_BASE,
                mem: 256 * 1024 * 1024,
                steps: u64::MAX,
                quiet: false,
            };
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--elf" => {
                        i += 1;
                        r.elf = Some(args.get(i).ok_or("--elf needs a value")?.clone());
                    }
                    "--bin" => {
                        i += 1;
                        r.bin = Some(args.get(i).ok_or("--bin needs a value")?.clone());
                    }
                    "--kernel" => {
                        i += 1;
                        r.kernel = Some(args.get(i).ok_or("--kernel needs a value")?.clone());
                    }
                    "--append" => {
                        i += 1;
                        r.append = Some(args.get(i).ok_or("--append needs a value")?.clone());
                    }
                    "--base" => {
                        i += 1;
                        let v = args.get(i).ok_or("--base needs a value")?;
                        r.base = parse_u64(v).ok_or_else(|| format!("bad address: {v}"))?;
                    }
                    "--mem" => {
                        i += 1;
                        let v = args.get(i).ok_or("--mem needs a value")?;
                        r.mem = parse_size(v).ok_or_else(|| format!("bad size: {v}"))?;
                    }
                    "--steps" => {
                        i += 1;
                        let v = args.get(i).ok_or("--steps needs a value")?;
                        r.steps = parse_u64(v).ok_or_else(|| format!("bad count: {v}"))?;
                    }
                    "--quiet" => r.quiet = true,
                    other => return Err(format!("unknown option: {other}")),
                }
                i += 1;
            }
            if r.elf.is_none() && r.bin.is_none() && r.kernel.is_none() {
                return Err("run needs --elf <file>, --bin <file> or --kernel <Image>".into());
            }
            Ok(Some(r))
        }
        other => Err(format!("unknown command: {other}")),
    }
}

fn run(args: RunArgs) -> Result<ExitCode, String> {
    let (mut machine, handles) = default_machine(args.mem);

    let image = if let Some(path) = &args.elf {
        let data = std::fs::read(path).map_err(|e| format!("cannot read {path}: {e}"))?;
        load_elf64_aarch64(&mut machine.bus, &data).map_err(|e| e.to_string())?
    } else if let Some(path) = &args.kernel {
        // AArch64 Linux Image: header with magic "ARM\x64" at 0x38 and the
        // load offset at 0x08. The kernel expects X0 = DTB physical address.
        let data = std::fs::read(path).map_err(|e| format!("cannot read {path}: {e}"))?;
        let text_offset = if data.len() >= 0x40 && &data[0x38..0x3c] == b"ARM\x64" {
            u64::from_le_bytes(data[0x08..0x10].try_into().unwrap())
        } else {
            0x8_0000 // headerless Image: the conventional offset
        };
        let load = memmap::RAM_BASE as u64 + text_offset;
        let img = load_flat(&mut machine.bus, &data, load).map_err(|e| e.to_string())?;

        let bootargs = args.append.clone().unwrap_or_else(|| {
            "console=ttyAMA0 earlycon=pl011,0x9000000,115200n8".to_string()
        });
        let dtb = emu_loader::dtb::build_virt_dtb(memmap::RAM_BASE as u64, args.mem, &bootargs);
        let dtb_pa = memmap::RAM_BASE as u64 + args.mem / 2;
        load_flat(&mut machine.bus, &dtb, dtb_pa).map_err(|e| e.to_string())?;

        machine.cpu.set_gpr(0, dtb_pa);
        machine.cpu.set_gpr(1, 0);
        machine.cpu.set_gpr(2, 0);
        machine.cpu.set_gpr(3, 0);
        if !args.quiet {
            eprintln!(
                "[emu] kernel Image at {:#x} (text_offset {:#x}), DTB at {:#x} ({} bytes)",
                img.entry,
                text_offset,
                dtb_pa,
                dtb.len()
            );
        }
        img
    } else {
        let path = args.bin.as_ref().unwrap();
        let data = std::fs::read(path).map_err(|e| format!("cannot read {path}: {e}"))?;
        load_flat(&mut machine.bus, &data, args.base).map_err(|e| e.to_string())?
    };
    machine.cpu.pc = image.entry;
    // Default firmware-style stack near the top of RAM (guest code may switch).
    machine.cpu.sp = memmap::RAM_BASE + args.mem.saturating_sub(0x1000);

    if !args.quiet {
        eprintln!(
            "[emu] entry={:#x} segments={} ram={} bytes",
            image.entry, image.segments, args.mem
        );
    }

    // Run in chunks so UART output streams out live.
    let mut total_steps = 0u64;
    let mut report: Option<RunReport> = None;
    let mut remaining = args.steps;
    while remaining > 0 {
        let chunk = remaining.min(50_000);
        let r = machine.run(chunk);
        total_steps += r.steps;
        if !args.quiet {
            let out = handles.take_uart_output();
            if !out.is_empty() {
                use std::io::Write;
                let stdout = std::io::stdout();
                let mut lock = stdout.lock();
                let _ = lock.write_all(&out);
                let _ = lock.flush();
            }
        }
        match r.reason {
            ExitReason::BudgetExhausted => {
                remaining -= r.steps;
                if r.steps == 0 {
                    report = Some(r);
                    break;
                }
            }
            _ => {
                report = Some(r);
                break;
            }
        }
    }
    let report = report.unwrap_or(RunReport {
        steps: total_steps,
        reason: ExitReason::BudgetExhausted,
    });

    if args.quiet {
        let out = handles.take_uart_output();
        if !out.is_empty() {
            use std::io::Write;
            let _ = std::io::stdout().write_all(&out);
        }
    }

    if !args.quiet {
        eprintln!("[emu] stopped after {} instructions: {:?}", total_steps, report.reason);
    }
    Ok(match report.reason {
        ExitReason::Device { code } => ExitCode::from((code & 0xff) as u8),
        ExitReason::Halted => ExitCode::from(0),
        ExitReason::Exception(e) => {
            eprintln!("[emu] {e}");
            ExitCode::from(2)
        }
        ExitReason::BudgetExhausted => ExitCode::from(3),
    })
}

/// Launch the BlueStacks-style web UI (game-controls editor + shell).
/// Optionally boots a payload whose framebuffer and input queue are shared
/// with the UI. Blocks forever serving the UI.
fn run_ui(
    port: u16,
    w: u32,
    h: u32,
    bin: Option<String>,
    elf: Option<String>,
    base: u64,
    mem: u64,
) -> ! {
    use emu_devices::input::new_queue;
    use std::sync::{Arc, Mutex};

    let screen: emu_devices::SharedScreen = Arc::new(Mutex::new(emu_devices::Screen::new(w, h)));
    let has_payload = bin.is_some() || elf.is_some();
    let input = new_queue();
    let shared = emu_ui::new_shared_with_screen(
        screen.clone(),
        if has_payload { Some(input.clone()) } else { None },
    );

    if has_payload {
        let (mut machine, _h) =
            emu_devices::default_machine_with_io(mem, screen.clone(), input.clone());
        let image = if let Some(path) = elf {
            emu_loader::load_elf64_aarch64(&mut machine.bus, &std::fs::read(&path)
                .unwrap_or_else(|e| panic!("cannot read {path}: {e}")))
            .unwrap_or_else(|e| panic!("elf load failed: {e}"))
        } else {
            let path = bin.unwrap();
            let data = std::fs::read(&path)
                .unwrap_or_else(|e| panic!("cannot read {path}: {e}"));
            emu_loader::load_flat(&mut machine.bus, &data, base)
                .unwrap_or_else(|e| panic!("bin load failed: {e}"))
        };
        machine.cpu.pc = image.entry;
        machine.cpu.sp = memmap::RAM_BASE + mem.saturating_sub(0x1000);
        eprintln!("[emu] UI guest loaded: entry={:#x}", image.entry);
        std::thread::spawn(move || loop {
            let r = machine.run(20_000);
            if !matches!(r.reason, emu_core::ExitReason::BudgetExhausted) {
                eprintln!("[emu] UI guest stopped: {:?}", r.reason);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        });
    }

    let server = emu_ui::UiServer::bind(port, shared).expect("cannot bind UI port");
    eprintln!("[emu] UI listening on http://0.0.0.0:{}/", server.port);
    eprintln!("[emu] game-controls editor: toggle widgets on the screen, bind keys in the right panel");
    loop {
        std::thread::park();
    }
}

fn main() -> ExitCode {
    match parse_args() {
        Ok(None) => ExitCode::from(0),
        Ok(Some(args)) => match run(args) {
            Ok(code) => code,
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::from(1)
            }
        },
        Err(e) => {
            eprintln!("error: {e}");
            print_usage();
            ExitCode::from(1)
        }
    }
}
