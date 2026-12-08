# Architecture

`emu` is organized as a strict layer cake of dependency-free Rust crates. The
CPU engine never touches devices; devices never touch the CPU; the CLI glues
them into a machine. Everything is `#![forbid(unsafe_code)]`.

```
emu-cli ──► emu-devices ──► emu-core ──► emu-cpu
     └────► emu-loader ────┘
```

## Crate map (and the BlueStacks components they replace)

BlueStacks ships its functionality as a set of proprietary Windows DLLs and
services. This project implements **clean-room Rust equivalents** of each —
same job, own code. On Windows builds the Rust crates can be produced as
`.dll` (`cdylib`) with a C ABI if process boundaries require it.

| BlueStacks component (proprietary) | our crate / module | state |
|---|---|---|
| BstVM / LayerCake hypervisor core | `emu-core` + `emu-cpu` (interpreter now, JIT + KVM/WHPX/HVF later) | ✅ M1 |
| ARM↔x86 binary translation ("LayerCake") | `emu-translate` (planned) | ⬜ M7 |
| HD-Player rendering / Hyper-G graphics | `emu-gpu` (planned: host GL/Vulkan translation) | ⬜ M5 |
| HD-Agent / instance manager | `emu-instances` (planned) | ⬜ M9 |
| Input hooks / keymapping engine | `emu-input` (BlueStacks control set, schemes, profiles) | ✅ U1/U4–U6 |
| Macro recorder / script engine | `emu-macro` (planned) | ⬜ M9 |
| Shared folder / media manager | `emu-media` (planned) | ⬜ M9 |
| BstDevice / Android glue (adb, camera, GPS, sensors) | `emu-devices` + `emu-adb` (planned) | partial |
| UI shell (app player, sidebar, settings) | `emu-ui` (web shell + controls editor) + `emu-player` (native, planned) | 🔨 U2–U5 |

## emu-cpu — the engine

* `Cpu` — architectural state: X0–X30, SP, PC, PSTATE (NZCV/DAIF), EL,
  SP_ELx, exclusive monitor, system registers (`SysRegs`).
* `exec::execute()` — decoder/executor matching the ARM ARM top-level
  encoding groups (bits 28:25, with the B/BL immediate-overlap quirk
  handled). Integer instruction set complete for boot workloads; LSE
  atomics, pair exclusives and the stage-1 MMU landed in M2. FP/SIMD
  lands in M3.
* Exception model: SVC/BRK/HLT + bus faults with ESR/ELR/SPSR; vectors via
  `VBAR_EL1` when installed, otherwise reported to the host (`ExitReason`).
* `asm` — label-based mini-assembler used by tests and (later) synthesized
  guest trampolines (keymapping injection, translation stubs).
* Timer counter (`CNTPCT_EL0`) and generic-timer compare state are shared
  with devices through `Arc` so the sysreg view and the MMIO view never
  diverge.

**Planned evolution (M3, M10):** FP/SIMD register file + FPCR/FPSR, GICv3
sysregs + PSCI stubs, then a threaded-code/JIT backend behind the same
`Cpu` API, and optional hardware-virtualization backends (KVM/WHPX/HVF)
for same-ISA guests. The M2 `mmu` module already provides stage-1
translation (4 KiB granule, blocks + pages, TLB, fault syndromes).

## emu-core — memory & machine

* `SystemBus` — physical address decode: RAM regions (unaligned access OK,
  like AArch64 normal memory with SCTLR.A=0) + MMIO windows (naturally
  aligned). `Bus` trait (from `emu-cpu`) is the CPU's only memory view.
* `Machine` — run loop: CPU step → device tick → counter advance → exit
  polling; returns `RunReport { steps, reason }`.
* `ExitReason` — `Halted` (HLT), `Device { code }` (test finisher),
  `Exception`, `BudgetExhausted`.

### Memory map (qemu-virt-inspired)

| base | size | device |
|---|---|---|
| `0x0010_0000` | 4 KiB | test finisher (32-bit write = VM exit code) |
| `0x0800_0000` | 192 KiB | GICv3 distributor (`+0x00000`) + redistributor (`+0x10000`: control + SGI frames) |
| `0x0900_0000` | 4 KiB | PL011 UART0 (console), SPI 33 |
| `0x0901_0000` | 4 KiB | generic timer register view (PPI 30 / 27) |
| `0x0902_0000` | 4 KiB | touch-input queue (packed down/move/up events) |
| `0x0910_0000` | 8 MiB | framebuffer (XRGB8888 pixels @ `+0x1000`, regs @ `+0x00`) |
| `0x4000_0000` | `--mem` | RAM |

Following `qemu virt` conventions means device trees, Linux boot code and
Android images port with minimal churn.

## emu-devices

* `UartPl011` — DR/FR/CR/IMSC… TX drains to a shared host buffer (the CLI
  streams it), RX is a host-fed queue; RX interrupt via shared IRQ bitmap.
* `GicV2` — 96 lines, enabled/pending/active/priority state, IAR/EOIR
  handshake, priority-based acknowledge, level re-pend on EOIR.
* `GenericTimer` — CNTP/CNTV compare + control, PPI assertion on expiry.
* `TestFinisher` — CI-friendly VM exit.
* `FrameBuffer` — guest-writable display surface (WIDTH/HEIGHT/STRIDE/
  FORMAT/ENABLE/FLUSH regs, XRGB8888 pixels); pixels land in a shared
  `Screen` the UI serves version-by-version; `rotate` remaps the surface.
* `InputDevice` — guest-read touch queue (STATUS/POP/CLEAR regs, packed
  `type:id:x:y:aux` words via `pack_touch`); the keymapping engine's touch
  stream is injected here and IRQ-ready for the guest.
* IRQ routing: devices assert bits in a shared `IrqLines` bitmap; the GIC
  samples it. Single-core, level/edge modeled.

## emu-input — keymapping engine (BlueStacks control set)

`Scheme` = named profile of `Control`s + global settings (mouse sensitivity,
overlay opacity, tap passthrough, show-keys). Controls: tap spot, repeated
tap (rate + count), d-pad (4-key vector drag), **aim-pan-and-shoot** (mouse
look drag with sensitivity X/Y, fire-with-left-click tapping a configurable
fire point, suspend key), free look, script (tap sequences), swipe, zoom
(two-finger pinch), tilt, MOBA d-pad (360° cursor steering capped at a
radius), MOBA skill pad (**quick** hold-to-aim / **auto** tap / **manual**
arm-then-left-click cast, cancel key, dead zone), rotate (two-finger orbit).
Bindings accept modifier combos (`Ctrl + 8`). Schemes serialize to plain
JSON via the crate's zero-dep parser/printer; `presets` ships FPS/MOBA/
casual starting points.

## emu-ui — web shell + controls editor

`UiShared` (shared screen + input sink + engine + profile library) behind a
std-only HTTP server. Endpoints: `/api/state` (display + embedded scheme),
`/api/frame` (raw pixels, versioned), `/api/input` (key/pointer/look/scroll
events → engine → touch stream, mirrored into the guest queue),
`/api/scheme` + `/api/schemes` + `/api/scheme/activate|cycle` (profile
library persisted to `emu-schemes.json`), `/api/presets`, `/api/rotate`,
`/api/settings`, `/api/log`. The vanilla-JS client mirrors the BlueStacks 5
controls editor: 12-tile drag-and-drop palette, key pills, gear → advanced
settings, scheme dropdown, Ctrl+Shift+Q cycling, pointer-lock aim mode.

## emu-loader

ELF64 little-endian AArch64 (`ET_EXEC`/`ET_DYN`), `PT_LOAD` segments with
filesz/memsz handling, entry point extraction; flat binaries at a fixed base.

## Planned subsystems

* **emu-gpu (M5)** — display pipeline in stages: scanout framebuffer
  (virtio-gpu 2D) first, then a host-accelerated 3D translation layer
  (GLES/Vulkan passthrough, the "Hyper-G" equivalent).
* **emu-translate (M7)** — binary translation: ARM32 app compatibility on
  the ARM64 guest (modern Android dropped 32-bit; BlueStacks' LayerCake
  solves the mirror problem), plus the translation core reused later for
  the x86_64/KVM host path.
* **emu-player (M8)** — native app-player window around `emu-ui`'s
  controls-editor core (the web client is the current shell).
* **emu-instances (M9)** — multi-instance manager, instance sync.
* **emu-media (M9)** — host↔guest file exchange, clipboard, screenshots,
  screen recording, fake GPS, camera passthrough.

## Testing strategy

1. Unit tests per crate (decode semantics, flags, device registers,
   loader parsing, assembler encodings).
2. **End-to-end firmware tests**: the suite assembles real AArch64 payloads
   (UART hello, recursive Fibonacci with stack frames, flag/branch torture,
   BRK exception, MIDR sysreg read, ELF-wrapped image) and boots them on the
   full machine — asserting UART bytes and exit codes.
3. Milestone gates: Linux boot log smoke tests (M3), Android boot + adb
   shell smoke tests (M6), feature harnesses per player feature (M8+).
