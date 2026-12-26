# 酷狗在线能力调研（2026-12-24）

> 对应里程碑：v0.4.0 在线发现 P0（M4-01 接口 spike）
> 核对方式：以 EchoMusic 使用的上游 KuGouMusicApi（MakcRe/KuGouMusicApi）模块源码为请求形态依据，
> 在 2026-12-24 通过本地代理服务对酷狗真实接口做游客态实测，并把响应裁剪为 fixtures/kugou/ 下的录制样本。
> 所有实时测试均标记 ignored，不在常规 cargo test 中访问网络。

## 1. 通用约定

- MoreMusic 默认使用概念版（Platform::Lite）签名：appid 3116、clientver 11440、Android 签名盐
  LnT6xpN3khm36zse0QzvmgTZ3waWdRSA；请求由 KugouClient 统一附加 dfid/mid/uuid/appid/clientver/clienttime/signature。
- 需要 signParamsKey 的接口（歌手歌曲、FM、MV 详情、推荐歌单）统一使用
  md5(appid + 平台盐 + clientver + data)，实现见 mm-provider/src/signing.rs 的 sign_params_key_with_salt。
- 公开/游客态可用的接口已实际验证；需要登录的写接口只验证了请求体与响应信封契约，未在真实账号上执行写操作。

## 2. 搜索

| 分类 | 接口 | 方法/路由 | 游客态 | 结论 |
| --- | --- | --- | --- | --- |
| 单曲 | /v2/search/song | GET complexsearch.kugou.com，x-router: complexsearch.kugou.com | 可用 | 沿用既有 search；分页由服务端 pagesize/total 决定 |
| 歌单 | /v1/search/special | 同上 | 可用 | 实测返回 specialid/global_collection_id/specialname/nickname/img/song_count；搜索类型名是 special 而不是 playlist |
| 专辑 | /v1/search/album | 同上 | 可用 | 返回 albumid/albumname/singer/img/publishtime/songcount |
| 歌手 | /v1/search/author | 同上 | 可用 | 返回 PascalCase：AuthorId/AuthorName/Avatar/AudioCount/AlbumCount/VideoCount/FansNum |
| MV | /v1/search/mv | 同上 | 可用 | 返回 MvID/SingerName/MvName/Duration（秒）/Pic/MvHash/MixSongID |
| 综合 | /v6/search/complex | GET complexsearch.kugou.com | 失败 | 游客态返回 error_code 152（Parameter Error），响应还被 KG_TAG_RES_START 注释包裹；不满足可用要求 |

**综合搜索降级方案**：M4-03 的“综合”由 provider 并行（顺序）调用上述 5 个分类接口、每类取 4 条本地合并，
顺序为单曲、歌单、专辑、歌手、MV；has_more 取各类的并集，total 为各类 total 之和。
分类接口全部失败才返回错误，部分失败时仍展示可用分类。歌词/译名/有声分类不在 v0.4.0 范围，列 backlog。

## 3. 歌手与专辑

| 能力 | 接口 | 方法/头 | 游客态 | 字段与说明 |
| --- | --- | --- | --- | --- |
| 歌手列表 | /ocean/v6/singer/list | GET gateway.kugou.com；参数 hotsize/showtype=2 等 | 可用 | data.info[].singer[]：singerid/singername/imgurl/fanscount/albumcount/songcount/mvcount/intro；实现层做分组展平与去重 |
| 歌手详情 | /kmr/v3/author | POST openapi.kugou.com，x-router: openapi.kugou.com，kg-tid: 36 | 可用 | data 对象：author_id/author_name/sizable_avatar/song_count/album_count/mv_count/fansnums/intro/long_intro；长简介裁剪到 600 字内 |
| 歌手歌曲 | /kmr/v1/audio_group/author | POST openapi.kugou.com，kg-tid: 220 | 可用 | 请求体需要 appid/clientver/mid/clienttime/key(signParamsKey)/author_id/pagesize/page/sort/area_code=all；响应为顶层 total + data[] |
| 歌手专辑 | /kmr/v1/author/albums | POST openapi.kugou.com，kg-tid: 36 | 可用 | data[]：album_id/album_name/author_name/publish_date/sizable_cover/intro；该接口不返回 song_count，列表页曲目数按未知显示 |
| 新碟/推荐专辑 | /musicadservice/v1/mobile_newalbum_sp | POST gateway.kugou.com，JSON body | 可用（需正确 body 类型） | 查询串传 page/pagesize 会被酷狗拒绝为 20010 request fileds type error；必须把 page/pagesize/withpriv/apiver/token 放在 JSON body（数值类型）。data 按 chn/eur/jpn/kor 分组，provider 合并去重 |
| 专辑详情 | /kmr/v2/albums | POST openapi.kugou.com，kg-tid: 255 | 可用 | 既有实现；曲目继续走 /v1/album_audio/lite 全分页 |

## 4. 推荐与每日推荐

| 能力 | 接口 | 方法/头 | 游客态 | 说明 |
| --- | --- | --- | --- | --- |
| 推荐歌单 | /v2/special_recommend | POST gateway.kugou.com，x-router: specialrec.service.kugou.com | 可用 | body 含 special_recommend、platform=android、clienttime、key(signParamsKey)；data.special_list[]：specialid/global_collection_id/specialname/nickname/imgurl/intro；无曲目数 |
| 推荐歌曲 | /musicadservice/container/v1/newsong_publish | POST gateway.kugou.com，JSON body | 可用 | 响应为顶层 total/error_code/data[]（不是 data 包裹）；歌曲字段与 WebSong 模型一致（timelength 为毫秒） |
| 每日推荐 | /everyday_song_recommend | POST gateway.kugou.com，x-router: everydayrec.service.kugou.com | 可用 | body {platform:android, userid}；data.song_list[] 用 time_length（秒）；未登录传 userid=0 也能返回 30 首；登录后带真实 userid |

## 5. 私人 FM

| 能力 | 接口 | 方法/头 | 游客态 | 说明 |
| --- | --- | --- | --- | --- |
| 下一批歌曲 | /v2/personal_recommend | POST gateway.kugou.com，x-router: persnfm.service.kugou.com | 可用 | body 字段：action=play/like 反馈、clienttime(ms)、mid、platform=ios（避免 android 的 u_info 加密）、mode=normal、fakem、key(signParamsKey)、hash/songid、cur_mark；响应 data.song_list[] 与 cur_mark |
| 喜欢/取消喜欢/垃圾箱 | /v2/personal_recommend | 同上 | 请求契约已构造，实时冒烟仅验证可发送 | action=click_red / cancel_red / garbage；provider 在会话内保存 cur_mark 并随下一请求回传 |
| 退出/独立队列 | — | — | — | FM 状态机在 mm-app/src/fm.rs 保存普通队列快照与游标，退出时恢复原队列并暂停；FM 曲目不写入普通队列 |

## 6. 评论（只读）

| 能力 | 接口 | 方法/头 | 游客态 | 说明 |
| --- | --- | --- | --- | --- |
| 热门评论 | /mcomment/v1/cmtlist | POST gateway.kugou.com；参数在查询串，签名为空 body | 可用 | 查询参数：ver=6、mixsongid、need_show_image=0、p、pagesize、show_classify=0、show_hotword_list=0、extdata=0、code=fc4be23b4e972707f36b8a828a93ba8a；响应 count/list[]/current_page |
| 最新评论 | /r/v1/rank/newest | GET http://m.comment.service.kugou.com；签名查询 | 可用 | 参数：ver=10、code、mixsongid、extdata=歌曲 hash、schash=歌曲 hash、p、pagesize、ret_relativity_label=1、ret_images=0、hidden_cmt=1、reply_version=3；登录时补 clienttoken/kugouid |
| 楼层回复 | /mcomment/v1/hot_replylist | POST gateway.kugou.com；参数在查询串 | 可用 | 参数：childrenid=评论 special_child_id（AudioID，不是 special_id）、tid=评论 id、mixsongid、p、pagesize、code；status=1 且 err_code=60102 表示暂无回复，按空页处理 |

只读边界：不实现发送评论、回复、点赞、删除；复制文本仅使用终端 OSC52，不产生写请求。

## 7. MV（元数据与外链）

| 能力 | 接口 | 方法/头 | 游客态 | 说明 |
| --- | --- | --- | --- | --- |
| 歌曲关联 MV | /kmr/v1/audio/mv | POST gateway.kugou.com，x-router: openapi.kugou.com，kg-tid: 38 | 可用 | body {data:[{album_audio_id: MixSongID}], fields:"mkv,tags,h264,h265,authors"}；响应 data 为二维数组，需展平；无 MV 时为 [{}]，按 video_id/mv_name 过滤 |
| MV 详情 | /v1/video | POST gateway.kugou.com，x-router: kmr.service.kugou.com | 可用 | body 含 appid/clientver/clienttime/mid/uuid/dfid/token/key(signParamsKey)/show_resolution/data[{video_id}]；响应 data[0]：video_id/video_name/author_name/timelength(ms)/publish_date/intro/hdpic |
| 外部链接 | https://www.kugou.com/mv/{id}.html | 浏览器打开 | 可用 | HTTP 302 到 mvweb 播放页；终端不播放视频。provider.mvOpener 可配置命令模板（支持 {url} 占位符），未配置时 Linux xdg-open / macOS open / Windows cmd start；打开失败时复制链接并提示手动复制 |

## 8. 红心同步（唯一新增写操作）

| 能力 | 接口 | 方法/头 | 登录要求 | 说明 |
| --- | --- | --- | --- | --- |
| 定位「我喜欢」 | /v7/get_all_list | POST gateway.kugou.com，x-router: cloudlist.service.kugou.com | 需要 | 复用既有账号歌单接口；优先 is_def=2，其次名称精确等于 我喜欢/我喜歡；从结果 id 解出 CloudPlaylistRef 的 listid |
| 红心 | /cloudlist.service/v6/add_song | POST gateway.kugou.com；查询串 last_time/last_area=gztx/userid/token | 需要 | body：userid/token/listid/list_ver=0/type=0/slow_upload=1/scene="false;null"/data[{number:1,name,hash,size,sort,timelen,bitrate,album_id,mixsongid}]；hash 优先 128k |
| 取消红心 | /v4/delete_songs | POST gateway.kugou.com，x-router: cloudlist.service.kugou.com | 需要 | body：listid/userid/type=0/token/list_ver=0/data[{fileid: MixSongID}] |

**验证边界**：本环境没有可用的真实登录账号，因此红心写接口未对真实账号执行；
请求体字段与上游客户端一致并有单测（like_request_bodies_match_the_cloudlist_contract），
响应按客户端约定的 status=1/error_code=0 信封建模（fixtures/kugou/like-success.json）。
界面采用乐观更新 + 失败回滚：未登录时提示登录，不改变本地收藏 f 的状态；写失败时恢复原红心并 toast。

## 9. Fixtures 与测试对应

- 搜索：search-playlist.json、search-album.json、search-artist.json、search-mv.json（models::discovery_model_tests）
- 歌手/专辑：artist-list.json、artist-detail.json、artist-audios.json、artist-albums.json、albums-new.json
- 推荐/每日/FM：recommend-playlists.json、recommend-songs.json、daily-songs.json、personal-fm.json
- 评论：comments-hot.json、comments-newest.json、comments-floor.json
- MV：mvs-for-song.json、mv-detail.json
- 红心：liked-playlists.json、like-success.json
- 请求构造：fm_body_carries_platform_key_track_hash_and_cursor、like_request_bodies_match_the_cloudlist_contract
- 实时冒烟（ignored）：live_discovery_and_comments_smoke、live_personal_fm_smoke（2026-12-24 本机实测通过）

## 10. 风险与未覆盖项

- 酷狗私有接口可能调整参数或风控策略；综合搜索依赖分类合并，接口变化时各分类可独立降级。
- 最新评论使用上游的 http 评论服务域名；若网络环境限制明文 HTTP，该排序会失败，热门评论仍走 gateway HTTPS。
- 评论/歌词/有声搜索分类、发送评论、MV 终端内播放、云歌单任意写操作不在 v0.4.0 范围。
- 红心写路径与 FM 反馈路径的登录态成功响应未在真实账号验证；失败时界面回滚/保留 FM 会话并提示。

## 11. v0.6.0 新增能力 spike 记录（2026-12-26）

### M6-01 QQ / 微信扫码登录与 token 导入兜底

参考基准：本机 EchoMusic 渲染层调用（`src/renderer/api/user.ts`、`views/Login.vue`）与上游
`MakcRe/KuGouMusicApi` 的 `login_qq_qr_*` / `login_wx_*` / `login_openplat` 模块。

- **QQ**：概念版第三方 `client_id = 101706348`。流程为 `m_authorize(style=qr)` 提取 `src`
  `xloginUrl` → `xloginUrl` 收集 `pt_login_sig` → `ptqrshow` 返回 PNG 与 `qrsig` cookie（`hash33`
  得 `ptqrtoken`）→ `ptqrlogin` 轮询（`66` 等待 / `67` 已扫码 / `65` 过期 / `0` 确认）→ 从回调 URL
  或手动跟随最多 10 跳的非 HTTP 跳转（`Location`）提取 `openid` + `access_token`。
  外部请求使用浏览器 UA 与独立 Cookie 罐，不复用酷狗 cookie/Referer。
- **微信**：概念版 `appid = wx72b795aca60ad321`；微信公共接口 `cgi-bin/token` 与
  `cgi-bin/ticket/getticket(type=2)` 取 `sdk_ticket`，SHA-1 签名（毫秒时间戳）调 `sdk/qrconnect`
  得 `uuid`，二维码内容为 `connect/confirm?uuid=...`；长轮询状态 `408` 等待（超时续等）/ `404`
  已扫码 / `402` 过期 / `403` 取消 / `405` 确认（`wx_code` 经 `sns/oauth2/access_token` 换取
  `access_token` + `openid`）。
- **统一换取概念版 token**：`POST https://gateway.kugou.com/v6/login_by_openplat`（`x-router:
  login.user.kugou.com`，Android 签名盐，QQ `partnerid=1, third_appid=101706348`，微信
  `partnerid=36`）；请求体含 lite AES 的 `t1/t2`、随机 AES key 加密的 `params` 与 RSA `pk`；
  响应 `data.secu_params` 用同一 AES key 派生规则解密后复用既有 `finish_login` 逻辑。
- **token 导入兜底**：解析 `{"token","userid"}` JSON（兼容 `uid`/`user_id` 等别名与可选 `t1`）
  或 `token=...; userid=...` Cookie 串；先经 `profile`（失败再 `refresh`）在线校验后才写
  `accounts.json`（按账号 DPAPI）。
- **风控与验证边界**：当前测试环境没有可扫码的真实 QQ/微信/酷狗账号，因此 QQ/微信 live 扫码、
  openplat 在线解密和导入真实 token 均标记为**未实测**（代码与 fixture/模拟 HTTP 测试覆盖，
  不把模拟测试声称为线上验证）。若服务端返回风控/SSA 校验，错误文案明确引导使用 token 导入兜底，
  对应任务按里程碑规则在登录方式层面降级为“导入兜底可用 + 扫码标未验证/受限”。

### M6-04 外部歌单公开解析（第一波）

| 平台 | 链接形态 / 公开入口 | 解析路径 | 降级行为 |
| --- | --- | --- | --- |
| 网易云 | `music.163.com/playlist?id=`、`#/playlist?id=`、`163cn.tv` 短链 | `GET music.163.com/api/playlist/detail?id=` 取 `playlist`/`result.tracks`（`trackIds` 多于 `tracks` 时提示截断） | 非 200 code / 空列表给中文错误；可改纯文本 |
| QQ 音乐 | `y.qq.com/n/ryqq/playlist/{id}`、`c.y.qq.com/u?__=` | `c.y.qq.com/qzone/fcg-bin/fcg_ucc_getcdinfo_byids_cp.fcg`（Referer `y.qq.com`）解析 `cdlist[0].songlist` | `code != 0`（私密/风控）明确报错 |
| 酷狗 | `kugou.com/yy/special/single/{id}.html` 等 | 复用已登录 provider 的歌单曲目读取（`playlist_tracks`） | 空歌单报错；走既有签名与鉴权 |
| 酷我 | `kuwo.cn/playlist_detail/{id}` 等 | 先访问首页收集 `kw_token` cookie，再请求 `api/www/playlist/playListInfo` 带 `csrf` 头 | 业务失败或缺 `musicList` 报错 |
| 汽水音乐 | `qishui.douyin.com` / `music.douyin.com` 分享页 | 解析 HTML 内 URL 编码的 `RENDER_DATA` JSON 中的歌单数组（`track_list`/`trackList`/`tracks` 等） | 命中反爬/App-only 落地页（`qishui_blocked` fixture）时明确返回已降级提示并建议“歌名 - 歌手”文本 |
| Spotify / Apple Music | 公开分享链接 | 不做免凭据公开抓取承诺 | **spike 结论：不支持/需要凭据（blocked 降级）**，UI 与错误信息明确显示并建议纯文本导入 |
| 纯文本 | `歌名 - 歌手` 行（支持序号、制表符、全角破折号） | 本地解析后走同一酷狗匹配管线 | 跳过空行与 `#` 注释；无分隔符按纯标题搜索 |

匹配规则：标题规范化精确/括号后缀剥离/子串打分 + 歌手分词重合与时长容差加权，设保守接受阈值
（`score >= 62` 且标题基本匹配），宁可标为“未匹配”也不硬配错版本；后台逐首搜索带 120ms 礼貌间隔、
失败重试一次、连续 5 次搜索失败中止，全程检查取消标志并在最终确认后用一个 SQLite 事务写入。
所有解析器由 `fixtures/external_playlists/` 离线测试覆盖；外站真实在线分享页受网络/风控限制，
不在自动测试里伪造“已在线验证”。


## 12. v0.7.0（S7-01…S7-04）接口 spike 与实测记录（2026-12-27）

签名串格式（上游 `util/helper.js` 核对）：`signature = MD5(salt + 排序后拼接的 "k=v" + 请求体原始串 + salt)`；
概念版（lite）盐为 `LnT6xpN3khm36zse0QzvmgTZ3waWdRSA`，标准 Android 盐为 `OIlwieks28dk2k092lksi2UIkp`。
所有结论均通过本机实网请求或 MoreMusic 自身 client 代码实测：

| 能力 | 上游路径与请求格式 | 游客实测结果 | 实现与边界 |
| --- | --- | --- | --- |
| S7-03 概念版免费听 | `POST https://gateway.kugou.com/concepts/v1/ai/recommend_song`；query 仅 6 个公共参数（`dfid/mid/uuid/appid=3116/clientver=11621/clienttime`）+ `signature`（概念版盐，`clientver=11621` 已实测可用）；JSON body `{page,pagesize,source:2,userid,apiver:2}`（**必须是数字**，字符串会报 `20010`） | HTTP 200，`errcode=0`，`data.list` 返回歌曲（`audio_info` 内含 `hash_128/hash_320/hash_flac`、`timelength` 毫秒）；**返回曲目经现有 `stream` 成功解析出可播放 URL** | `KugouProvider::free_listen_songs`，分页上下文队列播放；音质/试听片段按现有交付音质与试听提示显示。Fixture `free-listen.json` |
| S7-04 刷歌（首页刷歌） | `POST https://gateway.kugou.com/homediscoverrec/v1/client/home_discover_rec`（`papi.kugou.com` 同路径实测 **404**，不可用）；query 用 `appid=1005, clientver=20809`（必须 ≥ 约 20489，否则上游静默返回空列表；本地概念版 `11440` 会被静默清空），加 `module_key=home_discover_rec, module_id=1, area_code=1, platform=android`；body `support="only_song", recall_type="song", pagesize, today_play_num, go_ky_extra` | HTTP 200，`errcode=0`，`data.items[].song_info` 返回歌曲（`hash_128/hash_320/hash_flac`、`timelength_128`、`songname`、`author_name`、`album_cover`）；**返回曲目经现有 `stream` 成功解析出可播放 URL** | `KugouProvider::brush_discover`，`mm-app` 独立 `brush: FmState` 会话复用保存/恢复普通队列模型（不污染普通队列）。上游该端点无已验证公开“不喜欢”反馈接口，`x` 仅跳过当前首并明确提示不上报，不做虚假反馈。Fixture `brush-discover.json` |
| S7-01 云盘列表与取流 | 列表：`POST https://mcloudservice.kugou.com/v1/get_list`，query `clienttime/mid/key=signParamsKey(clienttime,appid,clientver,lite盐)/clientver/appid/p=RSA大写hex({aes,uid,token})`，body 为 `playlistAesEncrypt({page,pagesize,getkmr:1})` 的 AES-CBC 二进制密文，响应为同 key 加密的 base64 密文；取流：`GET gateway.kugou.com/bsstrackercdngz/v2/query_musicclound_url`（`signCloudKey` = `md5("musicclound"+hash+pid+盐)`，pid=`20026`，bucket=`musicclound`，`kv_id=file_id`） | 云盘列表需要真实登录态（未登录直接返回 `ProviderError::Auth` 提示，不请求）；云盘 tracker 对公共测试 hash 返回 `error_code=82003`（未找到对应云盘文件业务码）而**不是** `20006` 签名错误，证明请求签名已被接受 | 只读列表（不含上传/删除）+ `cloud:...` TrackId 走云盘 tracker 取流（`stream` / `stream_fresh` / 流缓存均已接通）。契约 fixture 单测覆盖列表/URL 解析；**真账号云盘列表与自有文件取流需登录账号在发布前手测复验** |
| S7-02 已购单曲与专辑 | `POST gateway.kugou.com/openapi/copyright/v1/audio/get_goods`（`pagesize` 默认 50，`need_audio_info:1`，android 签名）；`POST .../openapi/v1/copyright/get_album_goods`（`pagesize` 15） | 接口为账号私有，需要真实 `token`/`userid`（未登录直接返回 `ProviderError::Auth` 并在「已购」页提示登录） | `purchased_songs` / `purchased_albums` 只读列表与专辑详情跳转；未登录提示已实测；**登录态成功响应需真实购买过的账号复验**（解析器对 `data.info/list/lists` 与常见包装字段做了兼容） |

新增 ignored live 测试（默认跳过，需 `--ignored` 运行）：
`kugou::login_tests::live_v070_free_listen_and_brush_resolve_and_playable_urls`、
`kugou::login_tests::live_v070_guest_auth_gates_and_cloud_url_signature`（本机于 2026-12-27 运行通过）。
