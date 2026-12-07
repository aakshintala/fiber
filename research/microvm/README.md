# microVM options for isolating a run on macOS and Linux

Researched 2026-12-07 for [#5743](https://github.com/aakshintala/fiber/issues/5743),
part of #5736 (v0.0.2). Primary sources only: vendor docs, repositories, release
metadata. Nothing here was benchmarked locally; no sudo and no installs.

## What Fiber has today

`docs/sandbox.md`: an opt-in OS sandbox for shell calls. Linux uses Landlock plus
seccomp; macOS uses Seatbelt through `sandbox-exec`. A confined call can read
almost everything, write only the workspace and temp, and open no socket at all
(no DNS, no localhost, no Unix sockets). It shares the host kernel. Each session is one process
(`docs/adr/0009-each-session-is-one-process.md`).

A microVM would add a separate guest kernel as the boundary, and would allow a
guest with real networking and its own filesystem. The cost is a VM per run plus
a way to move the workspace and a control channel in. The candidates differ most on
those two, so the table and notes below stress them.

## How to read the numbers

Every figure is tagged: **vendor-claimed** (the project states it, usually
backed by its own CI) or **measured** (an independent or first-party benchmark
with a method). I found no independent measurement in a primary source for any
candidate; no row is marked measured. Where a project gives no number, the cell says
"none published". Source dates are the date I read the page (2026-12-07) and the
release it described.

## Summary

| Candidate | Host platforms | Boot to usable process | Memory overhead per VM | Licence | Rust | Workspace in | Network | Nested virt on cloud |
|---|---|---|---|---|---|---|---|---|
| Apple Virtualization.framework | macOS (Linux guests, Apple silicon and Intel); API since macOS 11 | none published | none published | proprietary system framework | `objc2-virtualization` 0.3.2 (generated bindings) | virtio-fs (macOS 12+) | NAT (no entitlement), bridged, file-handle | n/a for the Mac; nested guests need macOS 15 and a supported chip |
| apple/containerization (Swift) | macOS 26 on Apple silicon; also Linux via cloud-hypervisor | "sub-second", vendor-claimed | none published | Apache-2.0 | none; Swift package | virtio-fs on Linux; macOS not documented in README | per-container IP; TAP on Linux | as Cloud Hypervisor |
| Firecracker | Linux with KVM, x86_64 and aarch64; no macOS | <= 125 ms to guest `/sbin/init`, vendor-claimed | <= 5 MiB VMM, 1 vCPU, 128 MiB guest, vendor-claimed | Apache-2.0 | written in Rust; community SDKs only, small | block devices (no virtio-fs listed) | network interface (tap), vsock | needs `.metal` or nested virt; vendor does not recommend nested |
| Cloud Hypervisor | Linux KVM and Microsoft MSHV, x86_64 and aarch64; no macOS | none published | none published ("low memory footprint" is a goal) | Apache-2.0 and BSD-3-Clause (per-file) | written in Rust on rust-vmm; unofficial REST client crate | virtio-fs via external `virtiofsd` | tap, vhost-user net | needs `/dev/kvm`; nested not documented in repo |
| libkrun | Linux KVM and macOS arm64 HVF; Windows upcoming | none published | none published | Apache-2.0 | `krun` / `libkrun` crate 1.19.8 and native Rust API; older `krun-sys` | virtio-fs built in | TSI over vsock, or virtio-net with passt or gvproxy | needs `/dev/kvm` |
| krunvm (CLI over libkrun) | same as libkrun | none published | none published | Apache-2.0 | binary tool, not a library | host volumes mapped | port exposure, "zero network configuration" | as libkrun |
| Kata Containers | Linux (KVM) | none published in README | none published | Apache-2.0 | agent and Dragonball VMM in Rust; not an embeddable VMM crate | via container runtime (virtio-fs) | via CNI | as underlying VMM |

## Per candidate

### Apple Virtualization.framework

- Platforms: macOS. `VZLinuxBootLoader` since macOS 11
  ([doc](https://developer.apple.com/documentation/virtualization/vzlinuxbootloader)).
  Nested virtualization: `VZGenericPlatformConfiguration.isNestedVirtualizationSupported`,
  macOS 15
  ([doc](https://developer.apple.com/documentation/virtualization/vzgenericplatformconfiguration/isnestedvirtualizationsupported)).
  The page does not name the chip. I recall M3 or newer but could not confirm it
  from the primary page, so treat that as unconfirmed.
- Workspace: `VZVirtioFileSystemDeviceConfiguration`, macOS 12+, exposes host
  directories to the guest by a tag; the guest runs `mount -t virtiofs <tag> <dir>`
  ([doc](https://developer.apple.com/documentation/virtualization/vzvirtiofilesystemdeviceconfiguration)).
- Network: `VZNATNetworkDeviceAttachment` (macOS 11, "doesn't require your app to
  have the" bridged-networking entitlement) and `VZBridgedNetworkDeviceAttachment`
  ([NAT](https://developer.apple.com/documentation/virtualization/vznatnetworkdeviceattachment),
  [bridged](https://developer.apple.com/documentation/virtualization/vzbridgednetworkdeviceattachment)).
- Rust: `objc2-virtualization` 0.3.2 (2025-10-04), generated bindings to the
  framework, about 419k downloads
  ([crates.io](https://crates.io/crates/objc2-virtualization)). The framework is
  Objective-C/Swift; a Fiber host would call it from Rust through these bindings
  and needs the `com.apple.security.virtualization` entitlement and a signed
  binary (Apple's requirement; I did not confirm this on a primary page in this
  pass).
- Boot time and memory: Apple publishes none. Licence: part of macOS, not
  redistributable.
- Memory ballooning is only partly supported: "Memory that a container's VM frees
  isn't returned to macOS" ([apple/container technical overview](https://github.com/apple/container/blob/main/docs/technical-overview.md), read 2026-12-07).

### apple/containerization

- Repo: `apple/containerization`, Apache-2.0, Swift, 9.0k stars, pushed
  2026-12-04; latest tag 0.59.0 and no GitHub release
  ([repo](https://github.com/apple/containerization)).
- It "executes each Linux container inside of its own lightweight virtual
  machine" and requires "macOS 26" on Apple silicon
  ([README](https://github.com/apple/containerization/blob/main/README.md)).
- Backends per the README: macOS uses Virtualization.framework
  (`VZVirtualMachineManager`); Linux uses one `cloud-hypervisor` subprocess per
  VM, with virtio-blk, virtio-fs (one `virtiofsd` per share), TAP networking and
  a guest agent over hybrid vsock. The integration suite on Linux runs only the
  cross-platform scenarios; "the full suite remains macOS-only for now."
- Boot time: "sub-second start times" from an optimised kernel and minimal root
  filesystem; no benchmark given. This is vendor-claimed.
- Memory: none published. `apple/container` (the CLI on top, 1.7.1,
  2026-11-06) says per-container VMs use less memory than a full VM and that
  boot is "comparable to containers running in a shared VM", with no figures.
- Rust: none. A Fiber host would run `container` / the Swift package as a
  helper, or drive Virtualization.framework directly.
- It is a container runtime (OCI images, ext4 creation), not a bare VMM.

### Firecracker

- Repo: `firecracker-microvm/firecracker`, Apache-2.0, Rust, v1.18.0
  (2026-11-09) ([repo](https://github.com/firecracker-microvm/firecracker)).
- Platforms: Linux host with KVM; Intel, AMD, and 64-bit Arm
  ([FAQ](https://github.com/firecracker-microvm/firecracker/blob/main/FAQ.md)).
  No macOS host.
- Numbers, all vendor-claimed and CI-enforced
  ([SPECIFICATION.md](https://github.com/firecracker-microvm/firecracker/blob/main/SPECIFICATION.md),
  on `m5d.metal` and `m6g.metal`, hyperthreading off): VMM threads' memory
  overhead "<= 5 MiB" for 1 vCPU and 128 MiB RAM, excluding the MMDS data store
  and workload-dependent; "<= 125 ms" from the `InstanceStart` call to the start
  of guest `/sbin/init`, with serial console disabled and a minimal kernel and
  root filesystem; VMM start to API socket within 8 CPU ms (wall clock 6 to 60
  ms).
- Devices: block (file-backed), network, vsock, entropy, pmem, rate limiters
  ([README](https://github.com/firecracker-microvm/firecracker/blob/main/README.md)).
  virtio-fs is not listed. A workspace goes in as a block device (a disk image)
  or over vsock; there is no live host-directory share.
- Nested virtualisation: needs `/dev/kvm`, so on EC2 "a `.metal` type" or one
  with nested virtualisation enabled
  ([getting started](https://github.com/firecracker-microvm/firecracker/blob/main/docs/getting-started.md)).
  Running inside a VM "is a setup Firecracker is not well tested with. For
  production workloads we recommend bare-metal hosts"
  ([prod host setup](https://github.com/firecracker-microvm/firecracker/blob/main/docs/prod-host-setup.md)).
  It also recommends turning nested virtualisation off for guests.
- Rust: the VMM is Rust but is run as a process driven over an API socket. SDK
  crates are third-party and small: `firecracker-rs-sdk` 0.1.0 (2025-02-09, 2.1k
  downloads), `firecracker-sdk` 0.0.3 (2025-11-07, 152 downloads). Fiber would
  most likely write its own thin client for the HTTP-over-Unix API.

### Cloud Hypervisor

- Repo: `cloud-hypervisor/cloud-hypervisor`, Rust on rust-vmm, v55.0
  (2026-11-19). `LICENSES/` holds Apache-2.0 and BSD-3-Clause (and CC-BY-4.0
  for docs); GitHub shows no single licence, so check per file
  ([repo](https://github.com/cloud-hypervisor/cloud-hypervisor)).
- Platforms: x86-64 and AArch64 (riscv64 experimental); hypervisors KVM and
  Microsoft Hypervisor (MSHV); minimum host kernel stated as 6.8 in the README
  text I read. No macOS host.
- Boot time and memory: goals "Low latency" and "Low memory footprint" only; no
  figures in the README. None published.
- Workspace: virtio-fs through the separate `virtiofsd` daemon (vhost-user).
  `cache=never` "reduces the overall footprint on host memory"; the guest needs
  kernel 5.10 or later ([docs/fs.md](https://github.com/cloud-hypervisor/cloud-hypervisor/blob/main/docs/fs.md)).
  `virtiofsd` is a second host process per share and is built separately.
- Network: tap through `--net`; example needs `cap_net_admin` on the binary;
  also vhost-user net.
- Rust: no official client crate. `cloud-hypervisor-client` 0.6.0 is an
  "Unofficial Rust crate for accessing the cloud-hypervisor REST API"
  (2026-05-19, 68k downloads). The workspace is crates but is a VMM, not a library.
- Nested virtualisation: the repo's `docs/nested_virtualization.md` does not
  exist; none documented.

### libkrun and krunvm

- Repos: `containers/libkrun` Apache-2.0, Rust, v1.19.8 (2026-11-06), 3.0k stars;
  `main` is "libkrun 2.0", which "will not be backwards compatible with the 1.x
  API/ABI"; production users should use a `stable-*` branch
  ([README](https://github.com/containers/libkrun/blob/main/README.md)).
  `containers/krunvm` v0.2.7 (2026-08-25), Apache-2.0
  ([repo](https://github.com/containers/krunvm)).
- Platforms: "KVM Virtualization on Linux, HVF on macOS/ARM64, and WHP on Windows
  (upcoming)". macOS build needs macOS 14 or newer
  ([building](https://github.com/containers/libkrun/blob/main/docs/building.md)).
  libkrun is the only candidate here that runs the same library on both of
  Fiber's hosts.
- Designed as an embeddable library: "a native Rust API and an autogenerated C
  API". Crates: `libkrun` 1.19.8 (3.3k downloads, 2026-11-06), `krun-sys` 1.10.1
  (2025-02-27, 58k downloads).
- Workspace: virtio-fs. The root filesystem is mapped through `FsDevice`
  (virtiofs). Its security model warns: "The VM boundary does not restrict host
  resources exposed through devices" and says not to treat the export path as a
  sandbox for the VMM process; confine the VMM with namespaces and a dedicated
  UID ([security model](https://github.com/containers/libkrun/blob/main/docs/security-model.md)).
- Network: two modes ([networking](https://github.com/containers/libkrun/blob/main/docs/networking.md)).
  TSI (transparent socket impersonation) forwards guest socket calls over vsock
  and the host VMM performs them, so no guest NIC is needed. The VMM then uses
  the host's network access, so it must be restricted (the docs say so). On
  macOS only `AF_INET` hijack works (no Unix sockets). Or virtio-net via passt or
  gvproxy.
- Boot time and memory: none published. Needs `libkrunfw` (bundled guest
  kernel) installed.
- Nested virtualisation: needs `/dev/kvm` on Linux; no cloud guidance in repo.
- krunvm is a CLI that builds microVMs from OCI images (buildah plus libkrun); not
  a library.

### Others considered

- Kata Containers 4.4.0 (2026-11-17), Apache-2.0, Rust agent and "Dragonball"
  VMM; a runtime that can sit over QEMU, Cloud Hypervisor, Firecracker or
  Dragonball ([repo](https://github.com/kata-containers/kata-containers)). It
  targets container orchestration, not an embedded per-run VM; heavy for Fiber.
- crosvm (Google, BSD-3-Clause, Rust): the origin of rust-vmm code shared with
  Firecracker ([FAQ](https://github.com/firecracker-microvm/firecracker/blob/main/FAQ.md));
  a ChromeOS VMM, not packaged for either host. Not pursued.
- gVisor (Apache-2.0, Go, release 20261130): a user-space kernel, not a VM. Out of
  scope for "microVM" but a lighter Linux-only alternative.
- Wrappers over Virtualization.framework: Lima 2.3.0 (Apache-2.0, Go) and Tart
  2.42.0 (Swift, licence reported as NOASSERTION on GitHub). They manage whole
  VMs, with startup and image management; not examined further.

## Cloud hosts and nested virtualisation

Microvm tools on Linux need `/dev/kvm`. A cloud machine gives it two ways: a
bare-metal instance, or nested virtualisation on a virtual one.

- AWS: nested virtualisation on virtual instances, announced 2026-02-16.
  Supported types (EC2 user guide): M7i, M7i-flex, M8i, M8id, M8i-flex, C7i,
  C7i-flex, C8i, C8id, C8i-flex, R7i, R7iz, R8i, R8id, R8i-flex, X8i, I7i, I7ie. All
  are Intel; Graviton is not listed. L1 hypervisors: KVM and Hyper-V. No extra
  charge. AWS "recommends ... bare metal instances" for performance-sensitive or
  strict-latency work
  ([AWS docs](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/amazon-ec2-nested-virtualization.html)).
- GCP: excludes E2, memory-optimised except M4 and M4N, ARM and AMD (except N4D).
  Only Linux KVM as the L1 hypervisor. "Nested VMs may see a decrease of 10% or
  more for CPU-bound workloads, and possibly more than 10% for I/O-bound
  workloads" ([GCP docs](https://docs.cloud.google.com/compute/docs/instances/nested-virtualization/overview)).
- Azure: not checked in this pass.
- Firecracker's own stance: bare metal recommended; nested is "not well tested".
- On the owner's Mac, nested virtualisation is only needed to run a VM inside
  a guest VM, not to run the microVM itself.

## Fit to Fiber's design

- The sandbox allows no sockets. A microVM run needs a way for the session to
  reach the hub and the model API. Options: a vsock channel the host proxies
  (Firecracker, Cloud Hypervisor, libkrun TSI, Apple vsock), or a NIC (tap/NAT).
  Which part of Fiber is inside the VM is the key question: only shell calls (the
  session stays on the host) or the whole session process (ADR 0009 holds, one
  process per session, but the process now lives in the guest).
- Workspace sharing differs sharply. Firecracker has no virtio-fs; the others do.
  A shared directory is read-write from the guest, so symlink and path-escape
  behaviour falls on the host-side daemon (`virtiofsd`, libkrun's passthrough, Apple's
  device). libkrun's docs say outright not to treat that as a sandbox.
- Git protected paths (sandbox.md) would have to be re-expressed: inside a guest
  with a copy-in, copy-out workspace they would not matter; with a shared mount
  they still would.

## Recommendation

- macOS arm64: libkrun for a Rust-embeddable VMM (HVF, virtio-fs, same
  library as Linux); Apple Virtualization.framework through `objc2-virtualization`
  if Fiber wants only Apple's supported stack and accepts signing and
  entitlements. Use apple/containerization only if Fiber wants OCI images and
  can require macOS 26.
- Linux x86_64: libkrun if one library across both hosts matters; Cloud Hypervisor
  with `virtiofsd` for a stronger KVM-side VMM and a REST API; Firecracker if
  the workspace can be a block device and the run is disposable (best documented
  start and overhead numbers).
- Neither choice is verified by a local test; both need a spike.

## Open questions

1. Measured boot time and memory per VM for each candidate on the owner's Mac and
   Linux box. No vendor figure is independent; only Firecracker and Apple state any.
2. Does the whole session (ADR 0009) run in the guest, or only shell calls? This
   decides the channel, the credentials the guest sees, and whether MCP servers
   run inside.
3. Workspace model: shared directory (virtio-fs) or copy-in/out (block device).
   How do protected-path rules and git worktrees fare through virtio-fs?
4. Which Apple chip and macOS floor does nested virtualisation need (not on the
   primary page I read)? Does Virtualization.framework require entitlements that
   a Fiber release binary can carry?
5. libkrun 2.0: is the Rust API stable enough to pin, or should Fiber use a
   `stable-*` branch and the C API?
6. Cloud: which instance family will v0.0.2 target, and is bare metal or nested
   virtualisation acceptable? Azure not covered here.
7. Guest kernel and image: who builds and ships it (libkrunfw, Apple's kernel
   configs, a Fiber-built kernel)?
