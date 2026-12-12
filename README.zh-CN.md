# Ballast

[English](README.md) · **简体中文** · [项目主页](https://tyrchen.github.io/ballast/zh-CN/) · [下载](https://github.com/tyrchen/ballast/releases)

Ballast 在 macOS 上监测内存压力，给主动接入的本地计算任务分配启动预算。默认只观察。它不会修改内核参数，也不会按名称终止其他应用。

在 64 GiB 的 Mac 上，默认预算为 40 GiB。第一个任务申报 36 GiB 后，再申请 36 GiB 就会被拒绝，退出码为 75。**只有通过 Ballast 启动的任务才会占用预算。** 实际分配量仍取决于程序本身。

## 安装

[Apple Silicon 预编译包](https://github.com/tyrchen/ballast/releases/tag/v0.1.1) 的编译目标是 macOS 13 及以上，实测环境为 macOS 27。安装包包含命令行程序、`ballastd` 快捷入口和原生压力监听器。二进制文件使用临时签名，未经 Apple 公证。如果系统阻止运行，可以从源码构建。

```sh
V=0.1.1
ARCHIVE="ballast-v$V-aarch64-apple-darwin"
BASE="https://github.com/tyrchen/ballast/releases/download/v$V"
curl -fLO "$BASE/$ARCHIVE.tar.gz" &&
curl -fLO "$BASE/$ARCHIVE.tar.gz.sha256" &&
shasum -a 256 -c "$ARCHIVE.tar.gz.sha256" &&
tar -xzf "$ARCHIVE.tar.gz" &&
mkdir -p "$HOME/.local/bin" &&
cp -R "$ARCHIVE/bin/" "$HOME/.local/bin/"
export PATH="$HOME/.local/bin:$PATH"
ballast service install
ballast status
```

请将 `~/.local/bin` 加入日常使用的 PATH。登录服务以当前用户身份运行，数据保存在 `~/.ballast`。

### 从源码构建

需要 Apple Silicon Mac、Xcode 命令行工具、rustup 和 Python 3。安装目录默认为 `~/.local/bin`。仅安装程序用 `make install`，同时启用当前用户的登录服务用以下命令。

```sh
git clone https://github.com/tyrchen/ballast.git
cd ballast
make service-install
ballast status
ballast top --limit 5
ballast history --since 1h
ballast --json status
```

`ballastd` 也可以直接在前台运行。同一状态目录只允许一个实例。原生 Dispatch 监听器不可用时，服务会显示 polling 并继续定期读取内核压力。通知是否显示取决于 macOS 的通知权限。

## 试用预算检查

```sh
ballast run --peak 36GiB -- /bin/sleep 30
```

在 30 秒内打开另一个终端，运行 `ballast check --peak 36GiB`。在默认配置的 64 GiB Mac 上，剩余预算为 4 GiB。这个例子只预留额度，不会实际占用 36 GiB 内存。

## 运行任务

```sh
ballast check --peak 36GiB
ballast run --peak 36GiB -- ./model-test --test-threads=1
```

`check` 只检查当下条件。`run` 在启动前预留申报的峰值，等待直接子进程退出后归还额度，正常情况下透传退出码。服务离线或预算不足时返回 75。只支持正整数 MiB 或 GiB。预算默认占物理内存的 5/8，64 GiB 机器上为 40 GiB。请把模型副本、缓存和临时缓冲都计入峰值。该机制无法限制进程的实际分配，尤其要避免同一进程并行加载多个模型。

使用 gpu-slot 时，先取得 GPU 租约，再执行 `ballast run`。监督对象只包含直接子进程。若包装器提前退出或把工作交给后台进程，Ballast 无法保证后代已经释放内存。

## 选择是否允许停止任务

可选配置文件为 `~/.ballast/config.yaml`。默认开启通知，允许自动退出的程序列表为空。下面的示例适用于 64 GiB 机器。

```yaml
budgetMiB: 40960
notifications: true
allowedExecutables: []
```

运行 `ballast config` 检查配置，运行 `ballast service restart` 应用修改。预算只能调低。只给可重试的原生计算任务授权，把可信的可执行文件真实绝对路径加入列表，并在本次调用中指定 `--on-pressure terminate`。支持 qwen4、llama-cli、llama-bench、llama-server、golden_greedy 及其带 16 位十六进制哈希的测试程序。脚本、硬链接文件和通用解释器不支持自动退出。

```sh
ballast run --peak 36GiB --on-pressure terminate -- /absolute/path/to/qwen4
```

危急压力下每次事件最多选择一个授权目标，要求实测占用至少达到物理内存的 10%。先发送 SIGTERM。只有在另行指定 `--allow-kill` 且五秒后仍满足条件时，才可升级为 SIGKILL。强制退出可能丢失未保存的数据。压力恢复正常满 30 秒后才允许新任务启动。

## 故障恢复

- `ballast status` 显示预算、观测状态、任务 ID 和 PID。失联任务会阻止新申请。先确认原计算已结束，再用 `ballast resolve <ID> --confirm` 清理未确认的许可。服务拒绝清理仍在心跳或已知 PID 仍存活的任务。
- `ballast service status` 检查登录项，`ballast service stop` 暂停，`ballast service start` 恢复。服务停止时监督者继续等待原有子进程，自动干预暂停。
- `ballast service uninstall` 移除登录项，保留程序和本地数据。历史最多保留七天、8192 条、32 MiB。状态目录包含私有许可，切勿公开。
- 本地开发可用 `BALLAST_HOME` 指向独立的 0700 目录。登录服务只使用默认目录。

## 开发

`make build` 构建 Rust，`make native` 构建 Swift 监听器，`make lint`、`make test` 和 `make audit` 运行本地检查。`make dist` 生成 arm64 压缩包和校验文件。

[MIT 许可证](LICENSE.md)
