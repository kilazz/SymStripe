High-throughput storage accelerator and user-mode virtual filesystem (WinFsp) for Windows. Aggregates mixed physical drives (NVMe, SATA SSD, HDD) into parallel arrays without repartitioning, data loss, or hardware RAID.

---

## Operating Modes

### 1. In-Place Game Optimizer (Symlinks)
Selectively offloads large archive containers (`.ucas`, `.pak`, media) to secondary drives via transparent NTFS symlinks.
- **Volume GUID Anchoring:** Resolves paths to `\\?\Volume{GUID}\...` to survive drive letter reassignment.
- **Unreal Engine Safe Mode:** Retains bootstrap packages (`pakchunk0`) on the primary drive; isolates metadata (`.utoc`, `.sig`) on fast storage while striping `.ucas` bulk containers.
- **Transactional Journaling:** ACID manifest logging, automated `.backup` fallback, and atomic rollback on crash/cancellation.

### 2. Virtual Storage Pool (VFS Z:)
Mounts arbitrary folders across disparate physical drives as a unified virtual volume.
- **Topologies:** Asymmetric RAID-0 (Striped), RAID-1 (Mirror), JBOD (Concatenated Capacity).
- **Asymmetric Weighted Striping:** Probing benchmark auto-calibrates drive throughput ratios (e.g., 2:1 schedule) so faster spindles are not bottlenecked by slower ones.
- **RAID-1 Smart Read Balancing:** Least Queue Depth (LQD) scheduling with native OS readahead.
- **Instant CoW Reflink Clones:** Intercepts `FSCTL_DUPLICATE_EXTENTS_TO_FILE` for zero-copy, sub-millisecond game and file cloning.

---

## Storage Engine Architecture

- **Windows 11 IoRing Acceleration:** Native zero-syscall batching (`CreateIoRing`, `BuildIoRingReadFile`, `SubmitIoRing`) with automatic fallback to Windows IOCP on Windows 10.
- **SIEVE Scan-Resistant RAM Cache (NSDI '24):** High-efficiency $O(1)$ cache eviction algorithm with zero queue reorganization on hit. Features lock-free Treiber stack buffer recycling (`BufferPool`) and sharded file inode tables (`ShardedFileNodes`) to eliminate thread contention. Includes dirty-reinsertion fallback on I/O error to prevent data loss.
- **Background Compactor (GC):** Periodic worker merges cumulative `.patch` delta chunks back into primary base blocks (`.raw`, `.lz4`, `.zst`) via atomic temporary file swapping without starving read queues.
- **Physical Spindle Safety:** Enforces dense sequential allocation on mechanical HDDs, strictly restricting `FSCTL_SET_SPARSE` to SSDs/NVMe to eliminate NTFS MFT extent fragmentation.
- **Dynamic L2 SSD Tiering:** Heat-map tracking via embedded B-Tree database (`redb`); automatically offloads frequently requested hot blocks from mechanical spindles to fast SSD storage.
- **NVMe Write-Back Burst Buffer:** Stages high-bandwidth write spikes on SSD storage and drains linearly to physical HDD members in the background.
- **Compression:** Streaming LZ4 and DirectStorage-tailored Zstd ATG (`WindowLog = 18`, 256 KB window).

---

## Diagnostics, Telemetry & Benchmarking

- **True Cold I/O Standby Purge:** Clears the Windows Standby List and shrinks the System File Cache working set via `NtSetSystemInformation` (privilege elevation: `SeProfileSingleProcessPrivilege`, `SeIncreaseQuotaPrivilege`) to measure true unbuffered hardware speed.
- **Asset Streaming Simulation:** Profiles storage engine IOPS, average latency, and streaming hitch metrics:
  - **1.0% Worst Latency (p99):** Identifies micro-stutter thresholds during open-world streaming.
  - **0.1% Worst Spike (p99.9):** Detects mechanical head seek stalls (>250 ms).
- **DirectStorage Profiler:** Queries volume driver stacks for BypassIO compatibility (`FSCTL_MANAGE_BYPASS_IO`).
- **Hardware Telemetry:** Direct physical drive S.M.A.R.T. polling and queue depth monitoring.

---

## UI & System Features

- **Slint GUI:** Native GPU-accelerated interface with resizable splitters, live dynamic matrix auto-refresh (`POOL_TOPOLOGY_DIRTY`), and per-block physical offset inspection.
- **Full Bilingual i18n:** Runtime switching between English and Russian (UI, file tree, topology tags, diagnostics logs).
- **Zero-Alloc SEH Crash Handler:** Top-level native exception filter writing to pre-allocated paths without heap allocation (`malloc`) to guarantee crash dumps during stack/heap corruption.
- **Background Service:** Headless auto-start background service (`--install-service`, `--service`, `--uninstall-service`).

---

## Requirements

- **OS:** Windows 10 / 11 (x64)
- **Runtime:** [WinFsp 2.0+](https://winfsp.dev/) (Required for VFS mode; optional for In-Place mode)
- **Privileges:** Administrator privileges required for virtual pool mounting, standby cache purging, and non-developer-mode symlink creation.

---

## CLI Usage

```
# Headless in-place game archive striping
SymStripe --apply-striping "C:\Games\Title" "D:\PoolTarget1" "E:\PoolTarget2"

# Inspect and recover interrupted operations
SymStripe --list-interrupted
SymStripe --recover

# Windows service management
SymStripe --install-service
SymStripe --uninstall-service
```
