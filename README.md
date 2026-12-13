<p align="center">
  <img src="icon.png" width="128" height="128" alt="VOD Scout 图标">
</p>

<h1 align="center">VOD Scout · 录播切片台</h1>

<p align="center">
  <b>从几小时的直播里，找到值得回放的那一分钟。</b><br>
  本地转写，按对白和弹幕找片段。多人团播可按角色分轨，选好后直接精剪、出片。
</p>

<p align="center">
  <a href="native/filmcraft/LICENSE-MIT"><img alt="License: MIT OR Apache-2.0" src="https://img.shields.io/badge/license-MIT%20%7C%20Apache--2.0-227d94?style=flat-square"></a>
  <img alt="Rust" src="https://img.shields.io/badge/built_with-Rust-168875?style=flat-square&logo=rust&logoColor=white">
  <img alt="Windows" src="https://img.shields.io/badge/runs%20on-Windows-227d94?style=flat-square">
  <a href="#状态"><img alt="状态：开发中" src="https://img.shields.io/badge/status-alpha-168875?style=flat-square"></a>
</p>

<p align="center">
  <a href="https://github.com/wlndysky/vod-scout/raw/refs/heads/main/docs/images/VOD-Scout-Astra-Mix.mp4"><img src="docs/images/Astra-Mix-16x9.jpg" alt="VOD Scout 实机演示：录播选段与团播字幕分轨（30 秒）" width="80%"></a>
</p>

<p align="center">
  <a href="https://github.com/wlndysky/vod-scout/releases/latest/download/vod-scout.exe"><b>下载 Windows 版</b></a> · <a href="https://github.com/wlndysky/vod-scout/raw/refs/heads/main/docs/images/VOD-Scout-Astra-Mix.mp4">30 秒实机演示（1080p）</a> · <a href="docs/images/Astra-Mix-4x3.jpg">4:3 封面</a>
</p>

<p align="center">
  <a href="#开始使用">快速上手</a>　·　<a href="#实机预览">实机预览</a>　·　<a href="#字幕识别">团播分轨</a>　·　<a href="#高能信号">本地选段</a>　·　<a href="#ai-分析">AI 与隐私</a>　·　<a href="#审看与出片">出片</a>　·　<a href="#架构">开发</a>
</p>

## 开始使用

在 Windows 上运行 `vod-scout.exe`。第一次使用，打开 **首选项 → 录播选段**，按需求准备模型。下载模型需要联网，也可以导入已有文件。模型就绪后，本地转写和分人不依赖云端 AI。

<p align="center">
  <img src="docs/images/vod-settings.png" alt="首选项 ▸ 录播选段：环境检测列出本地转写、说话人识别、AI 服务和默认文件夹的状态与操作入口" width="96%">
</p>

<p align="center"><sub>首选项 ▸ 录播选段：先看环境检测，缺什么就从右侧安装或配置。只做本地转写，不必添加 AI 服务。</sub></p>

| 想做什么 | 需要准备什么 |
| :--- | :--- |
| 已有字幕，直接选段 | 导入 SRT 或 VTT，不必重新转写 |
| 从音频生成字幕 | 在「本地转写」安装 SenseVoice-Small |
| 给多人对白分轨 | 在「说话人识别」检查 Nemotron 模型、运行时和可用设备 |
| 让 AI 推荐片段或校对 | 在「AI 服务」添加接口地址、模型和密钥，测试连接 |

## 从录播到切片

<p align="center">
  <img src="docs/images/vod-flow.svg" alt="导入录播 → 一键分析 → 审看候选 → 批量出片" width="100%">
</p>

1. **导入。** 在「录播选段」导入 FLV 或 MP4。同目录的同名字幕和 XML 弹幕可自动带入。
2. **分析。** 普通录播点「分析这场录播」。多人直播先从分析菜单切换至团播模式，输入人数并点对勾。只想在本地操作，选「不用 AI 找高能片段」。
3. **审看。** 点击候选回放，标记「保留」或「舍弃」。要改节奏，右键候选，选「在时间线中精剪」。
4. **出片。** 批量导出保留的候选，在状态栏看进度。输出目录可在「默认文件夹」中查看。

## 实机预览

<p align="center">
  <b>01　录播选段</b>　·　从整场回放里找到高能时刻<br><br>
  <img src="docs/images/vod-hero.png" alt="VOD Scout 的剪辑工作区：左边源监视器是整场 1 小时 42 分钟的直播回放，中间节目监视器播放 AI 挑出的片段「AI劝人减药真的会出人命」并叠着字幕，右边录播选段面板的概览条上排满了高能信号，下面列着 AI 和弹幕高峰找出的 32 个候选；底部时间轴上是这条片段和它自带的字幕轨" width="100%">
</p>

<p align="center"><sub><i>一场 1 小时 42 分钟的游戏直播回放：本机转写约 1 分钟，AI 读完整场约 20 秒，找出 18 个片段并起好标题。点开「AI劝人减药真的会出人命」，它就带着字幕轨落在时间轴上。</i></sub></p>

<br>

<p align="center">
  <b>02　团播分轨</b>　·　看清每句对白是谁说的<br><br>
  <img src="docs/images/vod-group.png" alt="四人团播精剪：中间预览带字幕的画面，右侧审看候选片段，下方按说话人排列字幕轨" width="100%">
</p>

<p align="center"><sub><i>四人团播「你们不是说好喝吗？」：从右侧候选打开精剪，沿着下方的字幕轨看谁在接话。没认出说话人的对白单独留在未知轨，回听后可以手动改归属。</i></sub></p>

## 字幕识别

**普通录播**　SenseVoice-Small 在本机 CPU 上转写，支持普通话、粤语、英语、日语和韩语。除了带时间码的对白，模型还能标出笑声和掌声。

**多人团播**　转写解决「说了什么」，分人解决「谁在说」。说话人识别可使用 Vulkan 加速。S1、S2 等编号只区分这场录播中的声音，不代表真实身份。多人抢话时，优先回听未知轨和交叠处，手动改正归属。

- **只看内容**：选择「仅按对白分析」，无需先给每句话分配角色。
- **调整样式**：在时间线上选中字幕，打开「文本 → 字幕」，按轨设置字体和颜色。
- **切回旧版**：在「字幕版本」里选择要用的版本，方便对比识别、导入和校对结果。

## 高能信号

本地分析会把相邻信号合成候选，保留前后的对话。没有命中时，也可以手动标记片段。

| 线索 | 判断依据 |
| :--- | :--- |
| SC / 舰长 / 礼物致谢 | 查找致谢和付费关键词，有弹幕时再核对观众名 |
| 念出 SC | 比对付费留言与字幕，即使主播没说「谢谢」也能找到 |
| 笑声 / 掌声 | 结合声音事件和字幕中的笑声表达 |
| 弹幕高峰 | 比较短时弹幕量和附近的常态水平，同时考虑参与人数 |

弹幕和画面对不上时，可利用主播念出 SC 的时间校准。多条线索一致后，程序会给出建议偏移，确认后再应用。

<p align="center">
  <img src="docs/images/vod-overview.png" alt="录播概览条：上面是整场的弹幕热度曲线，下面一排金色块是候选片段在录播里的位置" width="100%">
</p>

<p align="center"><sub>概览条：整场弹幕热度和候选位置一眼看全，点哪跳哪。</sub></p>

## AI 分析

> **发送前确认服务。** AI 分析和校对会把字幕内容发给你选定的服务，不发送原始音视频。请求可能包含上下文、高能信号，团播还可能包含相对时码、说话人编号和重叠信息。敏感录播可只用本地功能。

- **找片段**：AI 分段分析对白，给出标题、推荐理由和原话。点引用回听，再决定是否保留。某段失败时，已生成的候选仍可审看。
- **校对字幕**：先试听原句，再接受需要的修改。建议不会自动改写字幕。
- **控制费用**：长录播可能分多次请求，计费和缓存规则由服务商决定。

<details>
<summary>接口兼容与密钥存储</summary>

可以保存多套配置随时切换，每套填名称、接口格式、API 密钥、Base URL 和模型；接口格式支持 OpenAI Chat Completions（DeepSeek 等兼容服务）、OpenAI Responses、Anthropic Messages、Google Generative AI 和 Amazon Bedrock。密钥用 Windows DPAPI 加密后存入本地工作库（程序旁的 `data\vod.db`），只在发请求时解开。

</details>

## 审看与出片

从概览条跳到感兴趣的位置，点候选或字幕回听。可调整入点和出点，也可以右键「与下一个合并」，把铺垫和笑点留在一起。

<table>
  <tr>
    <td width="50%" align="center">
      <img src="docs/images/vod-panel.png" alt="录播选段面板：录播下拉框、概览条、搜索和状态筛选、候选列表（标题、入点、时长、来源和评分），底栏是分析按钮、待定 / 保留 / 舍弃 / 下一个，以及出片"><br>
      <sub>录播选段面板：候选、概览条和审片按钮都在一处</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/images/vod-program.png" alt="节目监视器播放候选片段，画面下方叠着识别出的字幕"><br>
      <sub>节目监视器：片段带着识别字幕直接播放</sub>
    </td>
  </tr>
</table>

<p align="center">
  <img src="docs/images/vod-timeline.png" alt="候选片段的精剪序列：时间轴最上面是紫色的字幕轨 C1，下面是视频 V1 和音频 A1，片段从 0 秒开始，前面没有空白" width="100%">
</p>

<p align="center"><sub>精剪序列：片段和字幕都从 0 秒开始，字幕是原生字幕轨，可以直接改字、改样式、导出 SRT。</sub></p>

| 成品 | 用途 |
| :--- | :--- |
| MP4 | 保留片段的视频，已精剪的片段按编辑结果导出 |
| SRT | 对齐片段的字幕文字和时间码，不包含分轨配色 |
| TXT | 标题、备选标题和推荐理由等投稿文案 |

要让视频直接显示角色配色，请在序列导出时选择烧录字幕。要做封面，可用「导出静帧」保存当前画面。

## 长录播与恢复

FLV 先建索引，再按需读取音视频。转写分段保存进度；任务中断后，回到原工程继续识别。遇到跳过音频的提示，先核对对应时段，再决定是否使用该段字幕。

## 状态

**Alpha · Windows**　以下是两场完整录播的实测结果，不是识别准确率或候选数量承诺。

| 实测素材 | 字幕 | 候选 | 审看时要注意 |
| :--- | ---: | ---: | :--- |
| 游戏录播 | 2,172 句 | 82 | 对照原声确认笑点和片段边界 |
| 四人团播 | 4,350 句 | 125 | 2,123 句有说话人归属，其余需回听；候选数含重试结果 |

两场都完成了精剪、视频和附件导出，以及工程重开。

## 架构

VOD Scout 基于 [FilmCraft](https://github.com/storytold/filmcraft) 构建。`vod/engine/` 负责分析和导出，`vod/ui/` 提供选段面板与设置，`vod/filmcraft.patch` 记录对上游的适配。

### 从源码构建

Windows 10 / 11、Rust 1.95+、MSVC C++ 构建工具和 Python 3.12+。从仓库根目录执行：

```powershell
python vod/prepare-craft-ui.py
cd native/filmcraft
cargo run -p filmcraft --features whisper
cargo build --release -p filmcraft --features whisper
```

<details>
<summary>独立模块与基座维护</summary>

升级底座：`vod/filmcraft.sh upgrade <FilmCraft 克隆> <提交>` 换成新版文件并重新打补丁，修好编译错误、跑完测试后，`vod/filmcraft.sh diff <FilmCraft 克隆>` 更新补丁。

| crate | 作用 |
| --- | --- |
| `vod-flv` | FLV 解封装：H.264、HEVC（codec id 12 与 enhanced FLV）、AAC；只扫标签头，按需读包 |
| `vod-media` | 把 FLV 录播接成 FilmCraft 媒体源：按 GOP 随机访问，参数变化处换解码器 |
| `vod-asr` | 本地字幕识别：kaldi 风格 fbank 前端、ONNX Runtime 上的 SenseVoice、按停顿切段 |
| `vod-signals` | 高能信号：致谢、念 SC、笑声 / 掌声、弹幕高峰、弹幕时钟校准、合并成时刻 |
| `vod-store` | 工作库：单一 `schema.sql` 自动对齐结构，DPAPI 加密密钥，字幕版本、弹幕、信号 |

</details>
