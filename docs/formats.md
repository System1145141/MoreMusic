# 格式支持矩阵（v0.7.0 更新：AIFF 渐进播放经 spike 验证后启用）

唯一事实源：`crates/mm-core/src/formats.rs` 的 `DECODABLE_EXTENSIONS` /
`UNSUPPORTED_FORMATS`。扫描默认扩展名（`mm-library` `DEFAULT_EXTENSIONS`）、
`config.toml` 默认 `library.extensions`、设置页校验与解码器文档全部引用同一张表；
不能在别处另写一份扩展名白名单。

## 可解码 / 默认扫描

| 扩展名 | 容器 / 编码（symphonia 0.6.1） | 本地解码 | 默认扫描 | 在线渐进播放 |
| --- | --- | --- | --- | --- |
| `mp3` | MPEG Audio Layer I–III | ✅ | ✅ | ✅ |
| `flac` | FLAC | ✅ | ✅ | ✅ |
| `m4a` | ISO BMFF / MP4（AAC、ALAC） | ✅ | ✅ | ❌ 整文件下载（moov 索引多在尾部） |
| `aac` | ADTS AAC | ✅ | ✅ | ❌ 整文件下载 |
| `ogg` | Ogg Vorbis | ✅ | ✅ | ✅ |
| `wav` | RIFF WAVE（PCM、ADPCM） | ✅ | ✅ | ✅ |
| `aiff` | AIFF（PCM） | ✅ | ✅ | ✅（v0.7.0 起，COMM/SSND 在文件头） |

说明：
- 解码器仍先按扩展名提示探测，失败时按文件内容再探测一次，所以扩展名写错或缺失的文件
  只要内容是上述容器仍可播放。
- 在线渐进播放策略在 `mm-app/src/stream_cache.rs`（`streamable_format`）；
  `aac` 在线整文件下载；`aiff` 自 v0.7.0 起走渐进播放。
- 本地 AIFF 解码由 `symphonia` 的 `aiff` feature 提供（根 `Cargo.toml`），
  `decode.rs` 有程序化生成 AIFF 的解码测试。

## 明确拒绝（不默认扫描，自定义时拒绝并提示）

| 扩展名 | 原因 | 行为 |
| --- | --- | --- |
| `ape` | symphonia 不支持 Monkey's Audio | 从默认扩展名移除；设置里输入会 toast/日志提示并忽略 |
| `dsf` | symphonia 不支持 DSD | 同上 |
| `wv` | symphonia 不支持 WavPack | 同上 |
| `opus` | symphonia 0.6.1 无 Opus 解码器 | 同上（原默认列表含 opus，但处于“扫描得到、播放失败”的不一致状态） |
| `wma` / `mpc` | 不支持 | 同上 |
| `aif` | 仅支持 `aiff` 扩展名 | 提示改用 `aiff` |

- 旧版 `config.toml` 若保留 `ape/dsf/wv/opus` 等自定义扩展，扫描时会被
  `normalised_extensions` 过滤并记录警告；设置页编辑时
  `parse_extensions_checked` 返回被拒绝项并 toast，过滤后仅保存可解码扩展名；
  全部被拒绝时回退默认可解码列表，而不是“什么都不扫描”。
- 旧库中已索引的 APE/DSF/WV/Opus 行不会被自动删除（扫描只清理缺失文件），
  曲目列表给这些行加 `⚠` 标记并在详情显示“格式不支持”及原因；曲目页 `x` 可只筛选
  这些行（`X` 取消），`X` 在曲目页弹出确认框提供“仅移出曲库索引（不删文件）”
  （`Library::remove_unsupported_from_index`）；启动时若发现这类旧行会一次性 toast
  提示。双击播放仍会得到解码错误提示；文件本身不会被删除。
- 在线渐进播放：`mp3`/`flac`/`ogg`/`wav`/`aiff` 流式起播；`m4a`/`mp4`/`aac` 整文件下载。
  **v0.7.0 PART-07 spike 结论**：AIFF 在仅 12 KB 头部字节时 Symphonia 即可 probe 并从
  COMM/SSND 解码音频（测试 `mm-audio` `aiff_streams_incrementally_from_growing_file_before_complete`），
  故纳入 `streamable_format`；m4a/mp4 在 `moov` 位于 `mdat` 之后时，Symphonia 非 seek 的
  `isomp4` 在顺序扫描到 `mdat` 即报错 `missing moov atom`（测试
  `mp4_without_moov_before_mdat_cannot_stream_while_growing`），强行走流式只会进入失败重试，
  因此保持整文件下载策略（如需支持仅限 faststart moov 前置文件，需额外下载层判别）。
- 对应测试：`mm-core` `formats::tests`、`mm-library` `scanner::tests`
  （默认表一致、拒绝不可解码扩展）与 `library::tests::remove_unsupported_from_index_*`、
  `mm-ui` track_list/state/keymap 旧行标记与筛选测试、`mm-audio`
  `decode::tests::decodes_a_generated_aiff`、`aiff_streams_incrementally_*`、`mp4_without_moov_*` 与 `unplayable_formats_are_rejected`。
