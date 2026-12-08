# emu — a BlueStacks-class Android emulator, 100% pure Rust

**Goal:** a production-grade Android emulator with the full BlueStacks feature
set — Android 13, app player, multi-instance, keymapping, macros, media
manager, and more — implemented **entirely from scratch in pure Rust**. Every
component that BlueStacks ships as a proprietary DLL has (or will have) a
clean-room Rust equivalent in this repository. No third-party crates: the
workspace builds with a stock `rustc` and nothing else.

> This is a long-horizon engineering program built milestone by milestone.
> See [`docs/ROADMAP.md`](docs/ROADMAP.md) for the plan and current status.

## Status

| milestone | state |
|---|---|
| M0 — workspace, build system, CI-ready test harness | ✅ done |
| M1 — AArch64 interpreter core + devices + boot pipeline | ✅ done |
| M2 — CPU completion: **stage-1 MMU**, exclusives + LSE atomics (CAS/SWP/LDADD, LDXP/STXP), translation faults | ✅ done |
| M3 — Linux kernel boot (FP/SIMD, PSCI, WFI, DTB, `--kernel` mode) | 🔨 in progress (support complete, 119 tests green) |
| M4 — virtio devices (blk / net / input / sound) | ⬜ |
| M5 — graphics stack (framebuffer → virtio-gpu → 3D) | ⬜ |
| M6 — Android 13 userspace boot | ⬜ |
| M7 — **ARM translation layer** (LayerCake-class) | ⬜ |
| M8 — **player UI/UX + keymapping** (BlueStacks-style) | 🔨 in progress (controls editor + engine live) |
| M9 — player features (multi-instance, macros, media, sync) | ⬜ |
| M10 — hypervisor backends (KVM/WHPX/HVF), JIT, production | ⬜ |

## What works today (milestones 0–3, U1–U6)

* **AArch64 interpreter** — full integer instruction set: data processing
  (immediate / shifted & extended register / 2- & 3-source), bitfield, extract,
  move-wide, PC-relative, all load/store forms (unsigned, unscaled, pre/post
  index, register offset, pair, exclusive, acquire/release), branches
  (B/BL/B.cond/CBZ/TBZ/BR/BLR/RET/ERET), system instructions (MRS/MSR,
  HINT/barriers, MSR-imm PSTATE ops, DC ZVA), exceptions (SVC/BRK/HLT with
  ESR/ELR/SPSR and VBAR vectoring).
* **FP/SIMD (scalar subset)** — FP load/store (B/H/S/D/Q incl. pairs and
  literals), FP arithmetic with fused multiply-add family, FP compare/select,
  FP↔GP moves and conversions (integer trunc with saturation, half/single/
  double converts with RNE), FRINT modes, FMOV imm, FPSR exception flags;
  FPCR rounding honored via round-to-nearest; 32 × 128-bit V registers;
  CPACR_EL1 access trap (EC 0x07). ADV-SIMD *integer* ops still decode as
  unknown (coming next in M3).
* **PSCI & idle** — `HVC`/`SMC` conduit with PSCI 1.1 (VERSION, CPU_OFF,
  CPU_SUSPEND, SYSTEM_OFF, SYSTEM_RESET, FEATURES, …), WFI fast-forwards the
  shared counter to the next enabled timer deadline.
* **Stage-1 MMU (VMSAv8-64, 4 KiB granule)** — TTBR0/TTBR1 regimes, 1 GiB /
  2 MiB blocks and 4 KiB pages, AF/AP/UXN/PXN permission checks, TLB with
  invalidation on TTBR/TCR/SCTLR writes and TLBI ops, translation/access-flag/
  permission faults surfaced as data & instruction aborts with correct
  ESR ISS (DFSC/WnR) and FAR_EL1.
* **Exclusives & LSE atomics** — LDXR/STXR/LDAXR/STLXR/LDAR/STLR,
  LDXP/STXP pair exclusives, CAS family, SWP / LDADD / LDCLR / LDEOR /
  LDSET / LDSMAX / LDSMIN / LDUMAX / LDUMIN.
* **Machine** — physical memory bus (RAM + MMIO with alignment rules),
  run loop with step budgets and exit reporting.
* **Devices** — PL011 UART (console), GICv2 interrupt controller (priority
  acknowledge, level/edge), ARM generic timer (CNTP/CNTV + PPIs), test
  finisher (CI exit).
* **Loaders** — ELF64 AArch64 (`PT_LOAD`, `.bss` zero-fill), flat binaries,
  and a **flattened-device-tree builder** describing the virt machine
  (CPU / memory / GIC / timer / PL011 / PSCI).
* **CLI** — `emu run --elf/--bin`, `emu run --kernel <Image>` (AArch64 Linux
  Image header parsing, generated DTB delivered in X0, `--append` for the
  kernel command line), `emu info`, live UART streaming, exit codes.
* **Mini-assembler** — build guest firmware/payloads programmatically with
  labels (used by the test suite and future tooling).
* **Keymapping engine (`emu-input`)** — BlueStacks control set: tap spot,
  repeated tap (rate + count), d-pad, **aim, pan and shoot** (fire-with-left-
  click at a configurable fire point, mouse sensitivity X/Y, suspend key),
  free look, scripts (tap sequences), swipe, zoom, tilt, MOBA d-pad (360°
  cursor steering), MOBA skill pad (**quick / auto / manual cast**, cancel
  key, dead zone), rotate; modifier combo bindings (`Ctrl + 8`); zero-dep
  JSON scheme (de)serialization; named scheme profiles with persistence
  (`emu-schemes.json`).
* **BlueStacks-style web UI (`emu-ui`)** — std-only HTTP server + vanilla
  JS client: window shell (Keyboard-and-mouse / Gamepad tabs, side rail),
  live guest display (`/api/frame` raw-pixel streaming), **Controls editor**
  panel with the 12-tile "Add controls" palette (drag & drop), white key
  pills with nub, blue-circle widgets, gear → advanced-settings modal,
  scheme dropdown (create/import/export, Ctrl+Shift+Q cycles profiles),
  Show-keys-on-screen toggle, pointer-lock aim mode (shooting mode), macro
  recorder, screenshot, rotate, volume.
* **Guest I/O devices (`emu-devices`)** — framebuffer MMIO (XRGB8888,
  versioned frames) feeding the web client, and a touch-input queue device
  (packed down/move/up events) that receives the keymapping engine's output.

## Quickstart

```console
$ cargo test                     # 119 tests: unit + end-to-end firmware boots
$ cargo build --release
$ ./target/release/emu run --bin payload.bin --base 0x40000000
$ ./target/release/emu run --kernel Image --mem 256M --append "console=ttyAMA0"
$ ./target/release/emu info      # memory map & engine info
$ ./target/release/emu ui --port 8080   # BlueStacks-style UI (web client)
$ # open http://127.0.0.1:8080 — controls editor, live display, keymapping
```

Build requirements: a Rust toolchain (1.80+) and a C linker. **No crates.io
access is needed** — the workspace has zero dependencies.

## Architecture (short version)

```
┌────────────────────────────────────────────────────────────┐
│ emu-cli          "emu" binary: run / ui / info commands    │
├────────────────────────────────────────────────────────────┤
│ emu-ui           web UI server · shared state · presets    │
│ emu-input        keymapping engine · schemes · JSON        │
│ emu-devices      UART · GIC · timer · framebuffer · input  │
│ emu-loader       ELF64 / flat image loading                │
├────────────────────────────────────────────────────────────┤
│ emu-core         SystemBus (RAM+MMIO) · Machine run loop   │
├────────────────────────────────────────────────────────────┤
│ emu-cpu          AArch64 interpreter · sysregs · assembler │
└────────────────────────────────────────────────────────────┘
```

Full design, memory map, and the BlueStacks component ↔ Rust crate mapping:
[`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md).

## Roadmap order (as committed)

1. **Core emulator** — CPU engine → Linux boot → Android 13 boot
2. **ARM translation layer** — LayerCake-class binary translation
3. **UI/UX + keymapping** — BlueStacks-style player, sidebar, keymapping
   editor (tap, pan/aim, MOBA pads, d-pad, shoot mode), macro recorder
4. **Everything else BlueStacks has** — multi-instance manager, instance
   sync, media manager, fake GPS, screenshots/recording, gamepad, eco mode…

## Development notes

* `rustfmt`-clean, `#![forbid(unsafe_code)]` everywhere in the emulation core.
* The test suite assembles real AArch64 payloads (hello world, recursive
  Fibonacci over the stack, flag/branch torture, BRK exceptions, sysreg
  reads) and boots them end-to-end on the full machine.
* Sandbox quirks (rustc-bin toolchain + GNU ld shim) are documented in
  `.cargo/config.toml`; a stock rustup toolchain needs none of it.

## License

Apache-2.0.
