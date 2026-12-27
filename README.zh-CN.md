# dg-lab-music

[![CI](https://github.com/Sn0wo2/dg-lab-music/actions/workflows/ci.yml/badge.svg)](https://github.com/Sn0wo2/dg-lab-music/actions/workflows/ci.yml) [![CodeQL](https://github.com/Sn0wo2/dg-lab-music/actions/workflows/codeql.yml/badge.svg)](https://github.com/Sn0wo2/dg-lab-music/actions/workflows/codeql.yml) [![Release](https://github.com/Sn0wo2/dg-lab-music/actions/workflows/release.yml/badge.svg)](https://github.com/Sn0wo2/dg-lab-music/actions/workflows/release.yml) [![Ask DeepWiki](https://deepwiki.com/badge.svg)](https://deepwiki.com/Sn0wo2/dg-lab-music)

> 将电脑播放的声音或麦克风输入实时转换为 DG-LAB 郊狼 2.0 和 3.0 的双通道脉冲。

[English](README.md) | **简体中文**

![终端实时显示 A 通道的波形、幅度和脉冲频率](.github/assets/preview.png)

## 本地预览

在可执行文件所在目录打开终端，播放一首歌，运行以下命令即可查看波形，无需连接手机或设备。

```sh
./dg-lab-music --preview
```

默认采集系统播放的声音，使用 `layered` 模式生成 A、B 两路脉冲。加上 `--hook` 后，按键和鼠标点击也会在音乐上叠加脉冲。按 `Ctrl+C` 停止。

## 连接设备

1. 让手机和电脑接入同一局域网，在 DG-LAB App 中连接郊狼，将两个通道的强度都调至零。
2. 在电脑上运行 `./dg-lab-music`，用 DG-LAB 4 的 Socket 控制功能扫描终端里的二维码。
3. 播放音乐，确认终端中的波形随声音变化，再从手机端缓慢调节强度。终端中的百分比表示波形幅度，设备强度由手机端控制。

局域网默认使用端口 `9998`。如果电脑有多张网卡，可用 `--ip` 指定手机能访问的电脑 IPv4 地址。无法直连时，可运行 `./dg-lab-music --relay` 使用官方中继。

## 常用选项

| 选项                           | 用途                                                                        |
| ------------------------------ | --------------------------------------------------------------------------- |
| `--mic --mode vocal`           | 采集默认麦克风，使用人声模式                                                |
| `--mode rhythm`                | 切换到节奏模式，还可选择 `guitar`、`piano`、`vocal`、`layered` 或 `spatial` |
| `--channel a`                  | 将两路脉冲混合到 A 通道，改用 `--channel b` 则只输出到 B 通道               |
| `--hook --mouse double`        | 键盘按键触发随机脉冲，鼠标按键触发双脉冲                                    |
| `--no-audio --bind Space=rise` | 关闭音频采集，仅用空格键触发渐强脉冲                                        |

以上选项均可搭配 `--preview` 试用。运行 `./dg-lab-music --help` 查看全部参数。

## 从源码构建

```sh
bash .cargo/opentui.sh
cargo build --release --locked
```

