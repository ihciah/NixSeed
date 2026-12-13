# NixSeed 设计

[English](design.md)

## 目标与约束

- 只通过 SSH 把运行 Debian 或 Ubuntu 的云 VM 原地转换为 NixOS：没有控制台，没有救援系统，也不调用云厂商 API。
- 在 384–512 MiB 内存下可用。
- 永不失联：
  - 不可逆点之前，旧系统必须原样回来；
  - 不可逆点之后，必须由一个已在本机证明过可达的系统接管。
- 不保留旧系统数据，结果是一个干净的 NixOS。

两点观察决定了整个设计：

1. eval 和构建 NixOS 所需的内存远超目标机，所以目标机只能*接收* store path。
2. 唯一已知能在这台机器上工作的系统是旧系统，包括它的驱动、网卡名、网络和上游防火墙。所以在擦除旧系统之前，新系统必须先在这台机器上证明自己能用。

## 组件

| 组件 | 位置 | 职责 |
|---|---|---|
| `nixseed`（Rust） | 操作者的机器（Linux 或 macOS） | 控制端：probe、构建、stage，并驱动目标机 |
| `nixseed-agent`（Rust） | 两个 NixOS 系统内 | guard、commit、confirm、lease |
| 工具箱 | 上传到旧系统的 `/run` | 静态的 busybox、kexec、zstd、`ip`；按目标架构按需构建 |
| `oldos/*.sh` | 旧系统（busybox sh） | 收集 facts、接收 store path、启动试运行 |
| NixOS 模块 | 用户的 flake | 把 facts 转成配置，构建 bundle |
| `nixseed-lab`（Rust） | 测试机 | 用官方云镜像起 QEMU VM，跑端到端场景 |

## 目标机上的状态

NixSeed 保存的所有东西都在旧系统不使用的 `/nix` 下：

```
/nix/.nixseed/state.json      { phase, lease_secs }：安装进度
/nix/.nixseed/manifest.json   两个系统的启动参数、引导器安装的磁盘与挂载点、facts
/nix/.nixseed/registration    闭包的 Nix 数据库注册信息
/nix/.nixseed/hostkeys/       旧系统 SSH host key 的副本（0600）
/nix/.nixseed/journal/        维护环境的日志
/nix/var/nix/gcroots/nixseed/ 两个系统的 GC root
```

- **phase**：`staged` → `committing` → `pending-confirm`。确认时上述内容全部删除。
- **角色**：当前系统的角色由内核命令行（`nixseed.role=maintenance`）和 `/etc/NIXOS` 判断，分为*旧系统*、*维护环境*和*最终系统*。

## 各阶段

### Probe

`collect.sh` 在工具箱的 busybox 下收集原始数据：
- os-release；
- `/proc` 中的 cmdline、mountinfo、partitions、modules；
- sysfs 里的块设备和网卡及其驱动，以及 udev 属性；
- 每块盘的第一个扇区；
- `ip -j` 输出的地址和路由，resolv.conf 和 resolved 的上游；
- EFI 和 Secure Boot 状态，kexec 限制；
- SSH host 公钥和 authorized keys。

控制端的 analyzer 把这些数据转成 `facts.json`（schema 带版本号）。私钥不会离开目标机。analyzer 的测试用 lab 采集的原始数据（`fixtures/`）。

### 构建

模块从 facts 推导出下列配置，都是可以覆盖的默认值：

- **文件系统**：按 UUID 挂载（含 btrfs subvolume），以及 `/boot`；UEFI 下还有 ESP。
- **GRUB**：只装当前使用的启动方式。BIOS 下装到引导盘；UEFI 下装到 removable EFI 路径，不怕 NVRAM 条目丢失。云镜像为两种启动方式各带了一套引导程序；commit 会把旧系统在两种方式下的引导程序都擦除。这样 NixOS 不用的那种方式就没有任何引导程序，而不是留着一个过期的旧引导程序，在机器换用那种方式启动时把新系统启动起来、或者启动到一半卡住。
- **initrd 存储驱动**：观察到的驱动，加上常见的云驱动集合。
- **systemd-networkd**，按 MAC 匹配网卡：
  - 旧系统有动态 IPv4 地址的地方开 DHCPv4；
  - 有动态 IPv6 或 RA 路由的地方接受 IPv6 RA（RA 通告时也就会跑 DHCPv6）；
  - 其余写静态地址和路由；网关不在任何网段内时加 `GatewayOnLink`。
- **sshd**：端口和 host key 不变；登录用户保留其公钥，并获得免密 sudo。

`system.build.nixseed` 就是 bundle，包含：
- 最终系统；
- 维护系统；
- 两者合并闭包的注册信息；
- manifest：两个系统的启动参数（内核、initrd、参数）、GRUB 要安装到的磁盘，以及引导器的挂载点。

**维护环境**是对最终系统做 `extendModules` 得到的：

- **文件系统**：
  - `/` 是 tmpfs；
  - 最终系统的根文件系统挂在 `/nixseed/disk`，其中的 `/nix` bind 到 `/nix`；
  - journal bind 到 `/nix/.nixseed/journal`，回退到旧系统后日志仍在。
- **swap 和 SSH**：
  - 不使用磁盘上的 swap；
  - sshd 监听最终系统的端口加上旧端口，使用复制过来的 host key；
  - root 接受 root 和登录用户的公钥。
- **启动失败处理**：设置 `panic=10 boot.panic_on_fail`，任何启动失败都会触发重启。

复用最终配置意味着：
- 试运行测的就是真实的内核、驱动和网络配置；
- 额外代价只有多一份 initrd 和 `/etc`，闭包约多 50 MB。

### Preflight

在旧系统上、写入任何东西之前检查：
- 构建 bundle 时用的 facts 仍然和机器一致：启动方式、根设备、引导盘、SSH 端口、用户和公钥、网络；
- 允许 kexec；
- 根文件系统受支持（可以在 LVM 上）；
- SSH 连入的地址在普通网卡上；
- `/nix` 不存在，或者是 NixSeed 自己创建的；
- 根分区放得下缺失的路径（NAR 大小的 1.5 倍再加 512 MiB）。

### Stage

1. 缺失的 store path 以 `tar | zstd` 的形式流式传输：构建机 → 控制端中继 → `/nix/.nixseed/incoming`。
2. 再逐个 rename 进 `/nix/store`，所以传输中断不会留下半个路径。
3. 之后按以下顺序写入：registration、GC root、manifest，最后写 state 文件。state 文件写好，才代表 stage 完整。

### Trial

`launch.sh` 用 `kexec_load` 加载维护环境的内核并切换过去。一次加载会在内存里同时放两份内核和 initrd：一份在加载器的缓冲区里，一份是内核自己的副本。`kexec_file_load` 和原版 kexec-tools 的缓冲区都无法回收；加上 aarch64 的内核未压缩、约 70 MB，512 MiB 的机器会被推到临界点，arm64 的加载在这里会随机失败。原因是内核分配重定位页表时不重试（`__GFP_NORETRY`），并且会跳过新内核将要占用的空闲页，所以成败取决于空闲页恰好落在哪里。NixSeed 用的 kexec-tools（`nix/kexec-tools.nix`）改为 mmap 这两个文件，留下的只是内核可以回收的 page cache。lab 实测：可用内存降到 274 MB 时原版就开始失败，mmap 版要降到约 107 MB 才开始失败；空闲的 512 MiB Ubuntu 24.04 约有 300 MB 可用。如果内存仍然不够，失败的加载不会留下任何改动，会重试（最多 10 次）。会禁止 `kexec_load` 的情况，preflight 已经排除。切换不经过旧系统的 init（它可能卡住）：先让除第一个之外的 CPU 下线，再 sync，然后执行 `kexec -e`；如果切换失败，就强制重启回旧系统。CPU 必须先下线，原因是 arm64 的 `kexec -e` 要等设备关闭之后才拔下这些 CPU，此时 blk-mq 会一直等待它们尚未完成的 I/O，永远等不到（在 Ubuntu 24.04 的内核上实际遇到过）。guard 从 NixOS 切回维护环境时也走同样的流程。控制端随后等待 SSH 连上，续约 guard 的 lease，并汇报失败的 unit。

接着运行 `nixseed-agent check`，检查 commit 将依赖、但只有 NixOS 自己才能回答的事情：GRUB 要安装到的磁盘和引导文件系统，在配置的名字下确实存在。这些名字是在旧系统上 probe 到的，而旧系统的 udev 规则可能创建 NixOS 不会创建的链接（云厂商的软件包就会这么做）。检查失败时，目标机回到旧系统。

回退路径：
- 内核或 initrd 失败：`panic=10` 触发重启，经固件回到旧系统。
- 系统起来了但不可达：guard 的 lease 到期后重启，回到旧系统。控制端随后从 `/nix` 展示维护环境的日志。
- 内核在进入用户态之前卡死：只能靠云厂商的硬重启，重启后同样回到旧系统。

`--trial-only` 到这一步就停，然后重启回旧系统。

### Commit（不可逆点）

commit 在维护环境中以 oneshot unit `nixseed-commit`（私有挂载命名空间）运行，由控制端启动，因此连接断开不会中断它：

```
check（与试运行时相同）
加锁（与 guard 共用）；phase ← committing
nix-store --load-db < registration
清空 /nixseed/disk，保留 nix/ 和 lost+found/（必要时先清除 immutable 标志）
擦除旧系统两种方式的引导程序：清空它的 ESP，清零它的 BIOS boot 分区，
  清掉这些分区所在磁盘 MBR 中的 GRUB 引导代码（保留分区表）
按 manifest 挂载 /boot 和 ESP，并清空它们
准备根：etc/NIXOS、host key、etc/mtab、system profile ← final
phase ← pending-confirm
布置 GRUB（见下）
nixos-enter: NIXOS_INSTALL_BOOTLOADER=1 switch-to-configuration boot
校验：grub.cfg 会 source nixseed/boot.cfg；UEFI 下 EFI/BOOT/BOOT{X64,AA64}.EFI 存在
sync
```

- **commit 失败**：目标机留在可达的维护环境里。修好配置后重新运行 `nixseed install` 即可。
- **commit 成功之后**：控制端用 `nixseed-agent reboot` 重启维护环境。这是强制重启，30 秒后若仍未重启则用 SysRq 兜底。

### 首次启动

`boot/grub/nixseed/boot.cfg` 存在时，GRUB 会加载它（通过 `boot.loader.grub.extraConfig`）。其中有：
- 两个菜单项，分别引导最终系统和维护环境的内核与 initrd 副本，都带 `panic=10 boot.panic_on_fail`；
- GRUB 环境块中的一个计数器：

```
if nixseed_tries == 1:
    nixseed_tries ← 0; save_env
    default ← nixseed-final
else:
    default ← nixseed-maintenance
fallback ← nixseed-maintenance
```

所以最终系统恰好只有一次启动机会：
- stage 1 失败：panic 后重启进维护环境。
- 启动成功但不可达：它的 guard 在 lease 到期后 kexec 进维护环境。如果 kexec 失败就 reboot，计数器同样会把它带到维护环境。

### Confirm

控制端以登录用户身份登入最终系统，然后执行 `sudo nixseed-agent confirm`。能登入本身就证明了网络、sshd 和认证都正常。

confirm 会删除 GRUB 菜单项和计数器、GC root 以及 `/nix/.nixseed`。之后的启动使用 NixOS 自己的 GRUB 菜单项。

### Guard

guard 是一个在两个 NixOS 系统中都于 `sysinit` 阶段启动的服务：

```
loop:
    持锁:
        state ← 读取 state.json             （没有则退出）
        action ← fallback(role, state.phase)
        if action 为空: 退出
        lease ← lease 或 now + state.lease_secs
        if now ≥ lease: 执行 action（仍持有锁）
    sleep

fallback(maintenance, staged)          = reboot            （回到旧系统）
fallback(final, pending-confirm)       = kexec 维护环境     （否则 reboot）
fallback(其他)                          = 无                （保持）
```

- **lease 续约**：控制端在每个可能耗时的步骤之前用 `nixseed-agent lease N` 续约。
- **与 commit/confirm 互斥**：commit 和 confirm 持有同一把锁，所以 guard 绝不会在它们执行到一半时动作。

### 续跑

`nixseed install` 会识别当前的角色和 phase，然后继续：

| 角色 | phase | 动作 |
|---|---|---|
| 旧系统 | 无 / staged | preflight、stage、trial、commit |
| 维护环境 | staged | bundle 必须和已 stage 的一致，然后 commit |
| 维护环境 | committing / pending-confirm | 等待正在运行的 commit；通过 `/nixseed/disk` stage（可能是新的）bundle；重新 commit |
| 最终系统 | pending-confirm | confirm |
| 最终系统 | 无 | 已经是 NixOS，停止 |

## 决策

| 问题 | 选择 | 备选及放弃原因 |
|---|---|---|
| 在哪构建 | 只在构建机 | 在目标机上（nixos-infect）：512 MiB 会 OOM |
| 如何试运行 | kexec 进 ME | GRUB 一次性条目：需要改写旧引导器，失败时可能把它弄坏；保留为 kexec 被禁用时的后续备选 |
| ME 是什么 | 最终系统的 `extendModules` | 独立的最小系统：更小，但测不到真实的内核、驱动和网络配置 |
| 试运行时的根 | tmpfs + 磁盘上的 `/nix` | 驻留内存的安装器（nixos-anywhere）：需要约 1.5 GB |
| 引导器 | 只装当前启动方式的 GRUB | systemd-boot：不支持 BIOS；两种方式都装：更多可能出错的地方 |
| 首次启动回退 | GRUB 计数 + guard | 只用 guard：拦不住 stage 1 失败；只用计数：拦不住 stage 2 不可达 |
| 旧系统 | commit 时擦除 | 挪到别处：需要空间，状态也更难推理；不是需求 |
| 另一种启动方式的旧引导程序 | commit 时擦除：那种方式从此没有引导程序 | 保留：旧引导程序会按同一个根分区 UUID 找到 NixOS 的 grub.cfg，可能把它启动起来，也可能卡在半路；两种方式都装：见"引导器"一行 |

## 残余风险

1. 试运行内核在进入用户态之前卡死，且没有硬件 watchdog：需要通过云厂商硬重启，重启后回到旧系统。
2. 维护环境在擦除旧系统时、或在 GRUB 装好之前崩溃（持续数秒到数十秒）：机器可能无法启动。
3. commit 之后 GRUB 本身无法启动（MBR、core.img 或 EFI 二进制损坏）。缓解手段：只装当前启动方式、安装后校验、使用 removable EFI 路径。
4. `/boot` 在 btrfs 或 LVM 上：GRUB 无法保存环境块，计数器不会推进，最终系统的 stage 1 失败会导致循环重启。

## Lab

`nixseed-lab` 全部以普通用户身份运行：
- 官方云镜像先用发布的校验和验证，再做成写时复制的 overlay；
- cloud-init seed 注入 lab 公钥和一个标记文件；
- QEMU 使用 KVM，固件为 SeaBIOS 或 OVMF；SeaBIOS 机器像真实 PC 一样带一块 VGA 卡，否则 Debian 13 的 GRUB gfxterm 会让机器反复重置；
- user 网络带 IPv6（`2001:db8:5::/64`），可选静态、on-link 或多网卡配置；
- 通过 QMP 模拟硬重启；
- aarch64 客户机在 TCG 下模拟为 Neoverse N1（AWS Graviton2 的核心）。QEMU 的 `max` CPU 带有云上没有的特性，Debian 13 的内核在 52 位 VA 下执行 `kexec_load` 会 oops。aarch64 的构建通过 `--build-host` 在 `builder-aarch64` 上完成，这是一台模拟的 Debian VM，装有 Debian 的 Nix。

`nixseed-lab scenario run` 为每个场景：
1. 新建一台 VM 并 probe；
2. 用 flake 模板安装 NixOS，可以附加一个故意破坏配置的模块；
3. 检查结果属于以下哪种：
   - *NixOS*：已确认，重启后依然是 NixOS，网络和旧系统一致；
   - *旧系统*：标记文件完好；
   - *已拒绝*：旧系统，且没有 `/nix`；
   - *维护环境*。

SSH host key 在首次连接时固定下来，所以任何一处 host key 变化都会让场景失败。

CI（`.github/workflows/`）在 GitHub 托管 runner 上运行 Rust 检查（fmt、clippy，以及 x86_64 和 aarch64 上的测试）、`nix flake check`（在 macOS 上也会构建 `nixseed`）和全部场景，每个场景独占一台 runner（矩阵来自 `scenario list --json`）：x86_64 客户机在 x86_64 runner 上用 KVM；aarch64 客户机在 arm64 runner 上运行，那里没有 KVM，所以用 TCG 模拟，但系统是原生构建的。
