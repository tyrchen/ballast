# Ballast v0.1.1

[English guide](https://github.com/tyrchen/ballast/blob/v0.1.1/README.md) · [简体中文指南](https://github.com/tyrchen/ballast/blob/v0.1.1/README.zh-CN.md)

## English

First public release for Apple Silicon Macs. Monitor system memory pressure, reserve a shared budget before launching jobs and inspect local history. Automatic termination requires explicit authorization. The budget cannot enforce a physical memory limit.

Download the arm64 archive and its SHA-256 checksum together. The archive targets macOS 13 or later and was tested on macOS 27. Binaries are ad hoc signed and not notarized. Source builds are documented in the guide.

## 简体中文

首个公开版本适用于 Apple Silicon Mac，支持系统内存压力监测、跨终端任务预算和本地历史查询。自动停止任务需要显式授权。预算检查无法强制限制实际内存分配。

请同时下载 arm64 压缩包和 SHA-256 校验文件。编译目标为 macOS 13 及以上，实测环境为 macOS 27。二进制文件使用临时签名，未经 Apple 公证。指南中提供了源码构建方法。
