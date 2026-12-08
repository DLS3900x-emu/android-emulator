# Roadmap

Sequencing is fixed: **core emulator → ARM translation → UI/UX + keymapping
(BlueStacks-style) → remaining BlueStacks features → production hardening.**

## Phase 1 — core emulator

### M0 · workspace & harness ✅
Crate layout, zero-dependency build, test harness, CI-ready.

### M1 · AArch64 interpreter core ✅
CPU state + decoder/executor (integer set), system registers, exceptions,
PL011/GICv2/timer/finisher devices, ELF + flat loaders, `emu` CLI,
mini-assembler, end-to-end firmware tests (41 green).

### M2 · CPU completion ✅
* ✅ MMU: stage-1 VMSAv8-64 translation (4 KiB granule; 1 GiB/2 MiB blocks
  + 4 KiB pages), TTBR0/TTBR1 regimes, TLB cache + invalidation (TTBR/TCR/
  SCTLR writes, TLBI ops), faults with DFSC/IFSC syndromes surfaced as data/
  instruction aborts (ESR ISS WnR field + FAR_EL1)
* ✅ LSE atomics (CAS/SWP/LDADD-family), LDXP/STXP pair exclusives,
  register-offset load/store vs LSE decode disambiguation (bits 11:10)
* FP/SIMD: register file, scalar+NEON subset used by Android userspace
  → folded into M3 (kernel + userspace boot need it)
* More sysregs: GICv3 sysregs, PSCI stubs → M3 with the Linux boot work
* Performance groundwork: decode caching, hot-block profiling → later

### M3 · Linux kernel boot
* ✅ FP/SIMD scalar subset (load/store incl. pairs & Q, arith, fused madd,
  compare/select, FP↔GP, conversions, FRINT, FMOV imm, FPSR flags)
* ✅ PSCI 1.1 over HVC/SMC (VERSION, CPU_ON/OFF/SUSPEND, SYSTEM_OFF/RESET,
  FEATURES); WFI fast-forwards the counter to the next timer deadline
* ✅ FP/SIMD/ID system registers (FPCR/FPSR, ID_AA64PFR0/MVFR*/CTR/DCZID…),
  CPACR_EL1 FP-access trap
* ✅ FDT device-tree builder (cpus/memory/gic/timer/pl011/psci) +
  `emu run --kernel Image --append "..."` boot mode (X0 = DTB)
* ✅ ADV-SIMD integer ops (NEON): shift-immediate, across-lanes, permute
  (UZP/TRN/ZIP), TBL/TBX/EXT, three-different (long/wide/narrow/PMULL),
  by-indexed-element (vector + scalar), FP16 two-reg/misc + pairwise
* ✅ GICv3: ICC_* CPU-interface system registers (verified encodings),
  GICR redistributor + GICD v3 MMIO, IRQ exception delivery to VBAR + 0x280,
  SGI generation via ICC_SGI1R_EL1
* ⬜ Boot upstream `Image` + DTB to a serial prompt; kernel selftests smoke run

### M4 · virtio devices
* virtio-mmio transport, virtio-blk (rootfs), virtio-net (user-mode stack
  in Rust: DHCP/DNS/TCP-IP), virtio-input, virtio-sound

### M5 · graphics stack
* virtio-gpu 2D scanout + host window (framebuffer display)
* 3D: GLES translation layer ("Hyper-G" equivalent), Vulkan-capable path
* Render loop, resize/DPI, vsync

### M6 · Android 13 boot
* Boot an Android 13 (arm64) system image to the launcher
* binder, ashmem/memfd, sdcardfs/FUSE, adbd integration (`emu-adb`)
* Audio in/out, camera stub, sensors, GPS

## Phase 2 — ARM translation (after core)

### M7 · `emu-translate` — LayerCake-class translation
* ARM32 app compatibility on the ARM64 guest (32-bit-only apps on
  64-bit-only Android, the exact problem BlueStacks' LayerCake solves)
* Translation core (decode → intermediate → codegen) reusable for the
  x86_64 hardware-accelerated host path later
* Compatibility matrix + per-app shims

## Phase 3 — UI/UX + keymapping (BlueStacks-style)

### M8 · `emu-player` + `emu-input`
* App player window: game view, sidebar (back/home/recent, volume, shake,
  screenshot, record, location, apk install…), settings screens
* Keymapping engine + editor: tap spots, pan/aim mouse-look, MOBA skill
  pads, d-pad, shoot mode (smart aim), multi-tap, key profiles per app
* On-screen control overlay with drag-and-drop editing, opacity/scale,
  import/export of keymaps
* FPS/instance HUD, fullscreen, high-refresh support

## Phase 4 — the rest of the BlueStacks feature set

### M9 · player features
* Multi-instance manager + instance sync (mirror actions across instances)
* Macro recorder & script editor (record/replay input, loops, branching)
* Media manager: host↔guest file exchange, clipboard sharing
* Fake GPS / location routes, device profiles (phone models), camera
  passthrough, gamepad support, notifications mirroring
* Screenshots + screen recording, APK sideloader UI, disk cleanup

### M10 · production hardening
* KVM / WHPX / Hypervisor.framework backends (same-ISA guests at native
  speed) with the interpreter as universal fallback
* JIT for the translation core, profiling, boot time optimization
* Eco mode (low CPU/GPU when idle), crash reporting, auto-update
* Packaging (Windows installer + Linux/macOS builds, cdylib DLL surface),
  signed releases, docs site

## Standing rules

* Pure Rust, zero third-party crates (std only) unless a milestone
  explicitly re-evaluates this.
* `#![forbid(unsafe_code)]` in all emulation crates.
* Every milestone lands with tests; end-to-end payload tests gate merges.
