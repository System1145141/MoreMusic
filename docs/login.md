# 概念版账号登录

MoreMusic 使用酷狗「概念版」（lite）接口登录，与 EchoMusic 的行为一致：EchoMusic
内部把 `platform` 固定为 `lite`，只有概念版 App 扫出的二维码才能完成登录。本项目的
`Platform` 同时保留标准版常量，便于对照与排错，默认仍是概念版。

## 平台常量

| 项 | 概念版 (lite) | 标准版 |
| --- | --- | --- |
| appid | 3116 | 1005 |
| clientver | 11440 | 20489 |
| 签名盐 (Android) | `LnT6xpN3khm36zse0QzvmgTZ3waWdRSA` | `OIlwieks28dk2k092lksi2UIkp` |
| signKey 盐 | `185672dd44712f60bb1736df5a377e82` | `57ae12eb6890223e355ccfcb74edf70d` |
| page_id | 967177915 | 151369488 |
| ppage_id | 356753938,823673182,967485191 | 463467626,350369493,788954147 |
| pid | 411 | 2 |

这些值定义在 `crates/mm-core/src/config.rs` 的 `Platform` 上，登录、签名与播放地址
请求都从这里取值；切换平台只需改配置 `[provider] platform = "standard"`。

## 设备身份

首次运行会生成 `device.json`（`AppPaths::device_file`）：

- `guid`：随机 UUID 形状的十六进制串，每个安装一份；
- `mid`：`guid` 的 MD5 十进制值（与参考客户端 `calculateMid` 一致），
  默认 guid 对应 `308741372901437977228425563242293240765`；
- `dfid`、`dev`、`mac`、`webgl`：请求头与签名需要的辅助字段。`mac` 目前是常量占位
  `02:00:00:00:00:00`（没有读取真实网卡），可用环境变量 `MOREMUSIC_MAC` / `MOREMUSIC_DEV`
  覆盖。

设备身份参与每一次签名，因此登录后不要随意删除 `device.json`；删除会生成新设备，
旧 token 仍可使用，但风控记录会变化。

## 凭据存储

登录成功后写入 `account.json`：

```json
{ "version": 1, "enc": "dpapi-current-user", "data": "<hex>" }
```

- `data` 是**十六进制**字符串（不是 base64）。DPAPI 分支里它是密文；只有
  `enc: "plain"` 时才是 `AuthMaterial` 的裸 JSON 字节；
- 明文内容是 `AuthMaterial` 的 JSON：平台、userid、token、t1、vip_type、vip_token、
  昵称、头像、设备身份与保存时间；
- Windows 上使用 DPAPI（当前用户）加密，只有同一 Windows 账户能解开；系统不支持时
  退回明文并在日志中告警（`enc: "plain"`）；
- 保存前会把上一份文件备份为 `account.json.bak`，写入是原子的；
- `--logout` 删除 `account.json`，备份保留，便于排查。

令牌只以 `token_hint()`（前 6 位加省略号）出现在界面与日志中。

## 扫码登录

1. `LoginClient::qr_ticket()` 取二维码：`key`、`url`（`https://h5.kugou.com/apps/loginQRCode/...`）
   与有效期（约 180 秒）；
2. TUI 用半块字符画出二维码（4 模块静区），窄于 70 列时退化为显示 URL；
3. 每 1.5 秒轮询 `qr_status(key)`：`Waiting` → `Scanned` → `Confirmed(AuthMaterial)`，
   过期返回 `Expired`；连续 5 次网络错误后中止并提示；
4. 确认后保存凭据、注入 provider，再拉一次资料（昵称、头像、会员等级）。

错误映射沿用参考客户端：`20018` 表示二维码属于其它平台（提示改用概念版扫码），
`34175` 表示该账号存在多份登录记录。

## 手机号登录

`send_code(mobile)` 请求短信；`login_code(mobile, code, userid)` 提交 6 位验证码。
手机号必须为 11 位大陆号码（`is_mobile`）；**provider 只接受严格的 6 位数字**
（`is_sms_code`），界面输入框放宽到 4–6 位（提示「请输入 4-6 位验证码」），不足 6 位
的验证码会在提交时被 provider 拒绝。短信接口带加密的 `secu_params`，与扫码共用同一套
lite 签名。

## 与播放器的集成

`KugouProvider::set_auth(Option<AuthMaterial>)` 把 cookie 与鉴权参数注入后续请求；
已登录时播放地址按 HiRes → Lossless → High → Standard 依次尝试，未登录时服务端只给
128 kbps 试听片段（约 60 秒）。登录后 `--play-online 晴天` 应返回高于 Standard 的音质。

## 命令行

```text
moremusic --login-qr       终端里画二维码并等待扫码（无 TUI）
moremusic --login-status   打印已保存账号的资料（别名 --whoami）
moremusic --logout         删除已保存的凭据
```

`--login-qr` 的退出码：登录成功 0，二维码过期或请求失败 1。

## TUI

侧栏「账号」或按 `U` 打开账号页（打开扫码页会自动取一张新二维码）：`Tab` 在「扫码登录 / 手机号登录 / 账号信息」间切换，
扫码页 `r` 刷新二维码，手机号页输入 11 位号码后 `Enter` 发送验证码、输入 6 位验证码后
`Enter` 登录，账号信息页可刷新 token、重新拉取资料或退出登录。

## 已验证与未验证

- 已验证：二维码获取与渲染、轮询状态机、错误文案、`--login-status`/`--logout`、
  凭据 DPAPI 往返、设备 mid 与参考客户端一致。
- 未验证（需要真实账号）：扫码确认后的 token 落盘、短信真实下发、token 刷新是否被接受、
  登录后高音质是否立即生效。
