# NixSeed

[![Rust](https://github.com/ihciah/NixSeed/actions/workflows/rust.yml/badge.svg)](https://github.com/ihciah/NixSeed/actions/workflows/rust.yml) [![Nix](https://github.com/ihciah/NixSeed/actions/workflows/nix.yml/badge.svg)](https://github.com/ihciah/NixSeed/actions/workflows/nix.yml) [![Lab](https://github.com/ihciah/NixSeed/actions/workflows/lab.yml/badge.svg)](https://github.com/ihciah/NixSeed/actions/workflows/lab.yml)

[English](README.md)

NixSeed 通过 SSH 把正在运行的云 VM 原地转换为 NixOS，不需要控制台，最低支持 384–512 MiB 内存的机器。新系统启动失败或无法连通时，机器会自己恢复：不可逆点之前回到旧系统，之后回到一个已验证可达的维护系统。

和现有方案的区别：
- [nixos-infect](https://github.com/elitak/nixos-infect) 在目标机上 eval 和构建，小内存机器会 OOM，而且没有回退。
- [nixos-anywhere](https://github.com/nix-community/nixos-anywhere) 会 kexec 进一个完全驻留内存的安装器，需要约 1.5 GB 内存，还要重新分区，同样没有回退。

> **状态：早期（0.1）。** 已在 QEMU lab 和一台真实的 AWS 实例上端到端测试过（见[开发](#开发)）。请先在可以丢弃的机器上试用，再用到重要的机器上。

## 工作原理

```
 构建机                          目标机
 ──────                          ──────
 probe ───── 只读 ────────────► 旧系统             facts.json：磁盘、启动方式、网卡、密钥
 构建 final + 维护环境
 stage ───── 缺失的路径 ──────► 旧系统 /nix        旧系统上其他内容不变
 trial ───── kexec ───────────► 维护环境           tmpfs 根，/nix 来自磁盘；必须可达
 commit ─────────────────────► 维护环境           清空旧系统及其引导，安装 GRUB
 首次启动 ───────────────────► NixOS              必须可达，否则回到维护环境
 confirm ────────────────────► NixOS              NixSeed 删除自身所有痕迹
```

- **构建全在构建机上**：所有 eval 和构建都在构建机上完成。目标机只接收 store path，用 zstd 流式压缩后直接写进它的 `/nix`。
- **维护环境（ME）**：就是你自己的配置，只把根换成了 tmpfs。它和最终系统用同一套内核、驱动、网络和 sshd，但启动时不碰磁盘。除内核和 initrd 外，它大约多占 50 MB 内存。试运行在擦除任何东西之前，先证明 ME（也就是你的网络配置）在这台机器上能用。
- **guard**：目标机上有一个 guard。控制端没有续约 lease 时，guard 会自行 reboot 或 kexec 回到安全状态，所以连接断开也不会让机器失联。

| 阶段 | 磁盘 | 失败时 | 回到 |
|---|---|---|---|
| probe、preflight、stage | 旧系统 + `/nix` | 什么都没改 | 旧系统 |
| trial | 未改动 | panic 后重启；不可达时 guard 重启 | **旧系统** |
| commit | 旧系统已清空 | 留在可达的 ME | 维护环境 |
| NixOS 首次启动 | NixOS | stage 1 失败由 GRUB 启动计数接管；不可达时 guard 执行 kexec | **维护环境** |
| 已确认 | NixOS | — | — |

重新运行 `nixseed install` 会从目标机当前所处的状态继续：
- commit 被中断：继续完成；
- 停在维护环境里：用修好的配置重试；
- 已装好但还没确认：直接确认。

## 要求

- **目标机**：
  - Debian 12/13 或 Ubuntu 22.04/24.04；x86_64（BIOS 或 UEFI）或 aarch64（UEFI）；
  - 根文件系统为 ext4、xfs 或 btrfs（可以在 LVM 上）；
  - 允许 kexec（没有 Secure Boot，没有内核 lockdown）；
  - 能用密钥以 root 或免密 sudo 用户 SSH 登录；
  - `/` 剩余空间约为闭包的 1.5 倍再加 512 MiB（`nixseed install` 会检查）。
- **构建机**：与目标机同架构的 Linux，装有 Nix 并启用 flakes；或者用 `--build-host` 指定一台这样的机器，且你的 SSH 用户需在其 `trusted-users` 中。`--build-host-option` 可以给它传 `ssh -o` 选项。
- **macOS**（Apple silicon）上也能运行 `nixseed`。无论目标机是什么架构，它的 Nix 都需要一台 x86_64-linux 的远程 builder（`nix.conf` 里的 `builders`，例如 nix-darwin 的 `nix.buildMachines`），用来构建上传到目标机的工具箱。系统本身由目标机架构的远程 builder 构建（aarch64 可用 nix-darwin 的 `nix.linux-builder`），或者用 `--build-host`。

## 用法

```sh
nix flake init -t github:ihciah/NixSeed       # 生成 flake.nix + configuration.nix
nix run github:ihciah/NixSeed -- probe --target root@203.0.113.7 --out facts.json
$EDITOR configuration.nix                    # 你的 NixOS 配置
nix run github:ihciah/NixSeed -- install --target root@203.0.113.7 --flake .#target
```

- `--sudo`：以非 root 用户登录时使用。`-i KEY` 和 `-o OPTION` 原样传给 `ssh`。
- `--trial-only`：启动维护环境后回到旧系统。这是一次 dry run，除 `/nix` 外不做任何改动。
- `--guard-timeout SECS`（默认 300）：NixSeed 发起的启动最多可以不可达多久，超时后目标机自行回退。
- `--build-host [user@]host[:port]`：在指定机器上构建，而不是本机。

模块会把 facts 转成以下几类配置的默认值：
- 文件系统；
- GRUB：只装机器实际使用的启动方式；
- initrd 驱动；
- systemd-networkd：旧系统用 DHCP 的地方用 DHCP，其余写成静态地址和路由；
- SSH：端口、host key、登录用户和公钥都保持不变。

这些都可以在 `configuration.nix` 里覆盖：
- `nixseed.network.enable = false` 关掉整个网络部分；
- `nixseed.access.enable = false` 关掉整个 SSH 访问部分；
- `nixseed.network.mode = "static-snapshot"` 把观察到的所有地址和路由都写死。

安装完成后，像管理普通 NixOS 主机一样管理它即可，例如用 `nixos-rebuild switch --target-host`。

## 限制

- GRUB 启动计数要求 `/boot` 所在的文件系统允许 GRUB 写入环境块（btrfs 和 LVM 不行）。否则 NixOS 在 stage 1 失败时会重启回它自己，而不是进入维护环境。
- 如果维护环境在擦除旧系统的过程中崩溃，机器会没有可启动的系统。这个窗口持续数秒到数十秒。
- 维护环境在试运行期间会运行你的服务，有外部副作用的服务会多执行一次。
- 首次启动时没有 `boot.initrd.secrets`。
- 暂不支持：RAID 或 LUKS 根、SSH 地址所在的 bridge/bond/VLAN、Xen PV。

## 开发

```sh
nix flake check                                    # 测试、clippy、fmt、模块 eval
nix run .#lab -- scenario list                     # 端到端场景（QEMU、KVM）
nix run .#lab -- scenario run all --jobs 5    # 用 --arch x86_64|aarch64 只跑一种架构
```

lab 以非特权进程在 QEMU 中启动官方云镜像，配置为 512 MiB、BIOS 或 UEFI、带 IPv6 的 user 网络。它用模板把 NixOS 装上去，然后检查每台机器最终落在什么状态。17 个场景覆盖：

- Debian 12/13 和 Ubuntu 22.04/24.04，BIOS 和 UEFI，以 root 或 sudo 用户登录；以及 aarch64 的 Debian 13 和 Ubuntu 24.04（UEFI）；
- 静态 IPv4 和 IPv6、/32 加 on-link 网关、双网卡、384 MiB 内存，以及磁盘空间不足（在任何改动之前就拒绝）；
- 必须回退的故意写坏的配置：维护环境没有网络或在 stage 1 失败（回到旧系统，aarch64 也测）；NixOS 不可达或在 stage 1 失败（回到维护环境，再重新运行 `nixseed install` 修好）。

每个以 NixOS 结束的场景还会检查网络与旧系统一致，并且旧系统的引导已全部清除。aarch64 客户机用 TCG 模拟，构建在一台同样模拟的 aarch64 构建机 VM 上完成，lab 会自动给它装好 Debian 的 Nix（在 aarch64 宿主机上则直接原生构建）。[CI](.github/workflows) 会对每次改动运行 Rust 和 Nix 检查以及全部场景，每个场景独占一台 GitHub 托管 runner。详见 [docs/design.zh.md](docs/design.zh.md)。

除了 lab，NixSeed 还在一台真实的 AWS t3.nano（Debian 13、BIOS、可见内存 434 MiB）上完成了转换，全程不到两分钟，维护环境和 NixOS 各占约 110 MiB 内存。

## 许可证

可任选 [Apache License 2.0](LICENSE-APACHE) 或 [MIT 许可证](LICENSE-MIT)。
