# 账号登录与多账号存储（v0.6.0）

MoreMusic 默认面向酷狗「概念版」（lite）接口（appid 3116 / clientver 11440），与
EchoMusic 的概念版客户端行为一致。除概念版扫码、手机号验证码外，v0.6.0 新增 **QQ 扫码**、
**微信扫码**（成功后经 `/v6/login_by_openplat` 换取概念版凭证）、**token / Cookie 导入兜底**
以及 **多账号列表与切换**。

> 平台签名说明：Kugou 请求签名使用配置中的 `provider.platform`（默认 `"lite"`）。概念版扫码、
> QQ/微信 openplat 换取的均为概念版凭证；若手动把 `provider.platform` 改为 `"standard"`，
> 非标准版签发的 token 可能无法通过接口校验。

## 平台常量

| 项 | 概念版 (lite) | 标准版 |
| --- | --- | --- |
| appid | 3116 | 1005 |
| clientver | 11440 | 20489 |
| 签名盐 (Android) | `LnT6xpN3khm36zse0QzvmgTZ3waWdRSA` | `OIlwieks28dk2k092lksi2UIkp` |
| signKey 盐 | `185672dd44712f60bb1736df5a377e82` | `57ae12eb6890223e355ccfcb74edf70d` |
| page_id | 967177915 | 151369488 |
| pid | 411 | 2 |

QQ/微信 openplat 使用的第三方应用参数（概念版）：
- QQ：`client_id / third_appid = 101706348`（`partnerid = 1`）；
- 微信：`appid = wx72b795aca60ad321`（`partnerid = 36`，`wx_code` 先经微信
  `sns/oauth2/access_token` 换 `access_token`/`openid`）。

## 设备身份

首次运行生成 `device.json`（`AppPaths::device_file`）：`guid`、`mid`（`guid` 的 MD5 十进制值）、
`dfid`、`dev`、`mac`、`webgl`。所有账号共享同一安装的设备身份，请登录后不要删除 `device.json`。
可用环境变量 `MOREMUSIC_MAC` / `MOREMUSIC_DEV` 覆盖。

## 多账号凭据存储（`accounts.json` v2）

v0.6.0 起主存储为 `<config-dir>/accounts.json`（版本 2），每个账号的 `AuthMaterial` **单独**
加密封装：

```json
{
  "version": 2,
  "current": 123456789,
  "accounts": [
    { "userid": 123456789, "enc": "dpapi-current-user", "data": "<hex>", "last_used_at": 1798200000 }
  ]
}
```

- `data` 是小写十六进制字符串；`enc = "dpapi-current-user"` 时是 DPAPI（当前 Windows 用户）
  密文，仅同一 Windows 账户可解；平台不支持 DPAPI（如 Linux/macOS）时回退 `enc = "plain"`
  并在日志与文档告警，文件权限设为 `0600`（Unix）。
- 非秘密摘要（昵称、头像、VIP 等级、保存时间、`last_used_at`）由内存中解封的 `AuthMaterial`
  派生，界面与摘要列表**不保存也不显示完整 token**（仅 `token_hint()` 前 6 位）。
- 保存/切换使用原子写入，非删除类写入前保留 `accounts.json.bak`；**删除账号时不写含被删 token
  的 `.bak`，并清除旧的 `accounts.json.bak`**，避免已删除凭据残留在备份文件中。

### 旧版单账号迁移

首次加载若 `accounts.json` 尚不存在而 `account.json`（v1）存在：
1. 将原 `account.json` 复制为 `account.json.v1.bak`（迁移快照），若旧 `account.json.bak` 不存在
   也会一并保留；
2. 生成包含该账号且 `current` 指向它的 `accounts.json`；
3. 保留原 `account.json` 不动，供回退到 v0.5.x 版本使用；v2 store 后续保存从不覆盖它。
4. 显式执行“删除当前账号凭据 / 退出并删除凭据 / `--logout`”时，会同时清除遗留的
   `account.json`（及旧备份），避免旧文件在回退版本时被自动加载。

损坏恢复：若 `accounts.json` JSON 损坏或个别条目无法解密，会先把损坏文件复制到
`accounts.json.bak` 再加载可恢复条目，不 panic。

### 切换与退出语义（M6-02）

- **切换账号（`AccountStore::activate(userid)`）**：更新 `current` 与 `last_used_at` 并落盘，
  App 随后：
  - 递增账号会话代际（`session_epoch`），作废所有旧账号在途的登录、资料、token 刷新回调；
  - 递增搜索/详情/评论/MV/歌词请求序号，丢弃已在队列中的 `ProviderEvent`；
  - 重建 `Arc<KugouProvider>`（清空 URL 缓存与私人 FM `cur_mark`）并 `fm_reset()`，同时重建
    `StreamCache` HTTP 代理/超时句柄；
  - 清空云歌单、「我喜欢」（云端红心列表）、在线详情栈、在线搜索结果、推荐/每日缓存、FM 会话、
    当前在线流恢复/下载/续播上下文；已持久化的多桶续播按 `account_scope`（`uid:<userid>`）
    保留在各账号自己的桶键下，**不会删除**；
  - 重新拉取当前账号资料、云歌单与「我喜欢」。**本地曲库、自建歌单、本地收藏 `f`、本地评分与
    本地播放历史保持共享，不受影响**（M6-03 本地听歌统计账本同样账号间共享）。
- **退出但保留账号（`LogoutKeep` / `AccountStore::deactivate()`）**：把 `current` 置为
  `None`（回到访客会话），**保留**该账号在已保存列表中的凭据，可在「账号列表」按 `Enter`
  一键切回，无需重新扫码。
- **删除凭据退出（`LoginAction::Logout` / 列表 `d` 确认）**：从 `accounts.json` 移除对应
  账号并清理遗留 `account.json` 凭据；删除当前账号时不会自动切到另一个账号，而是退回访客。

## 登录方式

### 1. 酷狗概念版扫码

`qr_ticket()` → 终端绘制（窄于 70 列退化为 URL）→ 每 1.5 s 轮询 `qr_status(key)`：
`Waiting` → `Scanned` → `Confirmed(AuthMaterial)`，过期 `Expired`。错误码 `20018` 表示用了
非概念版二维码，`34175` 表示多账号选择限制。

### 2. 手机号验证码

11 位大陆手机号（`is_mobile`），严格 6 位验证码（provider 侧 `is_sms_code`）。

### 3. QQ 扫码登录（M6-01）

流程：`openmobile.qq.com/oauth2.0/m_authorize`（`style=qr`）→ 解析 `src` 的 `xloginUrl`
（还原 `\xHH`）→ 带 QQ Cookie 访问 `xloginUrl` 收集 `pt_login_sig` → 请求 `ptqrshow` PNG
二维码（Cookie 中取 `qrsig`，`hash33` 计算 `ptqrtoken`）→ 解码 PNG 模块矩阵在 TUI 绘制 →
轮询 `ptqrlogin`：
- `66` 等待扫码、`67` 已扫码、`65` 已过期、取消码 → 已取消；
- `0` 确认：从回调 URL（或手动跟随最多 10 跳重定向的 `Location`）提取 `openid` 与
  `access_token` → `/v6/login_by_openplat`（`partnerid=1, third_appid=101706348`）→
  解密 `secu_params` 得到概念版 `AuthMaterial`。

外部 QQ 请求使用独立 Cookie/UA/Referer，不携带酷狗 cookie；`KugouClient` 仅用于酷狗自身签名
请求。窄终端无法完整显示矩阵时请拉宽终端窗口；按 `c` 可取消扫码，按 `r` 重新获取。

### 4. 微信扫码登录（M6-01）

流程：微信公众平台接口凭据（`client_credential` token）→ 获取 `sdk_ticket` →
`noncestr`/`timestamp`(ms)/`ticket` 的 SHA-1 签名 → `sdk/qrconnect` 取 `uuid` → TUI 绘制
`https://open.weixin.qq.com/connect/confirm?uuid=<uuid>` 二维码 → 长轮询 `qrconnect`：
- `408` 等待（长轮询超时视为继续等待）、`404` 已扫码、`402` 过期、`403` 已取消；
- `405` 确认：取 `wx_code` → 微信 `oauth2/access_token` → `/v6/login_by_openplat`
  （`partnerid=36`）。

### 5. Token / Cookie 导入兜底（实验性）

扫码或 openplat 触发风控（错误提示包含验证/风控并建议导入兜底）时，可在「账号列表」或账号页
按 `i` 选择「导入 token」。支持两种单行文本或 `.json`/文本文件路径：

1. JSON：`{"token":"...","userid":123456}`（`userid` 也接受 `uid`/`user_id` 字符串或数字；可选
   `t1`、`nickname`/`user_name`、`avatar`/`pic`、`vip_type`/`vipToken`）；
2. Cookie 串：`token=...; userid=123456; t1=...`（可带 `Cookie:` 或 `Authorization:` 前缀）。

导入后会先在线调用 `profile()`（若鉴权错误再尝试 `refresh()`）验证 token 有效性并补全昵称、
VIP 信息，**验证通过才落盘并设为当前账号**。提示：导入的凭证可能随官方风控或会话互踢立即失效，
属实验性功能。导入动作会开启新的账号会话代际，旧账号在途回复一律丢弃。

## 异步安全与自动续期

`LoginService` 使用双代际隔离：`qr_seq`（刷新/取消二维码）与 `session_seq`（账号 epoch）。
`LoggedIn`、`Refreshed`、`Profile`、`CodeSent`、`Failed` 事件都携带 `epoch`，App 仅接受
`epoch == login.session_generation()` 的事件。`KugouProvider` 的自动 token 刷新还会检查当前
安装的 token/userid 是否仍是刷新发起时的那一个，避免旧账号刷新在并发切换后覆盖新账号。

## 命令行

```text
moremusic --login-qr       概念版二维码无头登录，写入 accounts.json（同时成为当前账号）
moremusic --login-status   打印当前账号资料（别名 --whoami）
moremusic --logout         删除当前账号凭据并退出到访客（同时清理遗留 account.json）
moremusic --user-playlists / --playlist-songs N   使用当前账号读取云歌单
```

## TUI 操作摘要

账号页标签：`扫码登录` / `手机号登录` / `QQ登录` / `微信登录` / `账号信息` / `账号列表`。
- QQ/微信页：`r` 获取/刷新二维码，`c` 取消扫码；
- 通用：`i`/`I` 打开 token 导入对话框，`l` 确认后“退出并保留账号”（回到访客但保留列表凭据），`L`/`D` 确认后“删除凭据退出”；
- 账号列表页：`j`/`k` 移动选择，`Enter` 切换到该账号，`i`/`I` 导入 token，`d` 确认后删除所选已保存凭据，`l` 保留账号退出，`L`/`D` 删除凭据退出。

## 已验证与未验证边界

- 已自动验证：多账号 v2 加密封装与迁移备份、保留/删除退出、删除不写泄密 `.bak`、损坏恢复、
  token/Cookie 导入解析、QQ `ptuiCB`/`hash33`/URL 解析与 `ptqrtoken` 逻辑、SHA-1 标准向量、
  openplat 请求构造与 `secu_params` 解密往返、代际/账号切换缓存清理单元测试、酷狗 URL 缓存
  随账号变化失效与 FM 游标重置。
- 仍需真实账号/手机 App 手测（文档与 CI 不宣称已完成）：QQ/微信扫码真实手机确认与风控表现、
  openplat 返回 `secu_params` 在线解密、导入真实 token 后的会员音质、token 刷新被服务端接受、
  Windows 真机 DPAPI 跨账号隔离。
