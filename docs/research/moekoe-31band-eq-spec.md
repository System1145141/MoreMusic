# MoeKoe EQ 插件 · 实现级规格（逆向，只读）
对象：`C:\Users\15640\AppData\Roaming\moekoemusic\extensions\MoeKoe-EQ-Plugin-d3e67d3ea8cc1add48d6081f86d913f2402ab3fb\`
manifest v2.1.1 · `plugin_id: moekoe-equalizer` · `minversion 1.6.0` · 作者 且随风 · MV3 · permissions `[storage, scripting]`
行数：inject.js 3302 / content.js 2046 / background.js 374 / popup.js 139 / shared/constants.js 358 / shared/lzstring.js 410
目标：按此文档可在原生 Rust 音频引擎 + TUI 中复刻同等功能与听感。**所有公式为源码原文数值**，`v` = 滑杆 0..100。

## 0. 一句话总览
31 段 ISO 三分之一倍频程 peaking biquad（±6 dB）串在宿主 `<audio>` 的 `MediaElementSource` 之后；EQ 后接一个**固定并行总线式**效果段（23 个效果滑杆：21 个可听效果 + outputGain/stereoBalance，默认干路直通），再经 loudnessMax → limiter → 真峰值软削波 → 声像 → dither 输出；另有"不插入图"的线性相位模式用 4096 点 FIR Convolver 取代 31 个 biquad。

## 1. 进程与世界模型
两个 content_script 形成双世界：

| world | run_at | 文件 | 职责 |
|---|---|---|---|
| MAIN | document_start | `shared/constants.js`, `inject.js` | 唯一的音频实现（WebAudio 全图） |
| ISOLATED（默认） | document_idle | `shared/constants.js`, `shared/lzstring.js`, `content.js` | Shadow-DOM 面板、预设、分享码、存储 |
通信只有两条路：
1. `window.postMessage({source: MSG_SRC.MAIN|CONTENT, type, data}, location.origin || '*')`：content ↔ MAIN。
2. `chrome.runtime.sendMessage` / `chrome.tabs.sendMessage`：content ↔ background（popup 只与 background 说话，因 Electron 窗口里 popup 无法直接触达 content）。
`MSG_SRC` = `{CONTENT:'__moekoe_eq_content__', MAIN:'__moekoe_eq_main__', BACKGROUND:'__moekoe_eq_background__', POPUP:'__moekoe_eq_popup__'}`。content 侧对 runtime 消息强制校验 `message.source === MSG_SRC.BACKGROUND`，否则丢弃。

### 1.1 抓取音频（关键 hack，必须照抄语义）

```js
// 1) 包装构造器
var OrigAudioContext = window.AudioContext;
window.AudioContext = function(...a){ ctx = new OrigAudioContext(...a); return ctx; }  // 并保留 _origAudioCtor
// 2) 包装 createMediaElementSource
AudioContext.prototype.createMediaElementSource = function(el){
  try { return _origCreateMES.call(this, el); }
  catch (e) {
    if (e.name === 'InvalidStateError' && capturedAudioElement === el && isInitialized) {
      window.postMessage({source:MSG_SRC.MAIN, type:'compatibility-warning', data:{
        type:'loudness-normalization-conflict',
        message:'响度规格化与EQ插件冲突，响度规格化已失效。建议关闭主程序的"响度规格化"选项。'}});
      var dummy = this.createGain(); dummy.gain.value = 0;   // 宿主不崩，但静音
      return dummy;
    }
    throw e;
  }
};
```
含义：同一个 `<audio>` 第二次 `createMediaElementSource` 会抛 `InvalidStateError`。插件认为这是宿主在做"响度规格化"，于是返回一个 gain=0 的 GainNode 让宿主链路安静，并弹冲突提示。

### 1.2 偷换宿主输出 GainNode（`AudioNode.prototype.connect` 拦截）

```js
var origConnect = AudioNode.prototype.connect;
AudioNode.prototype.connect = function(destination){
  var r = origConnect.apply(this, arguments);
  if (!isDestroyed && !pluginDisabled && interceptConnectFlag
      && externalSourceNode && this === externalSourceNode
      && destination && destination.gain !== undefined) {
    externalGainNode = destination;            // 宿主音量节点
    interceptConnectFlag = false;
    setTimeout(function(){
      if (!isInitialized) insertEQBeforeGain();
      else { stereoPanner.disconnect(); stereoPanner.connect(ditherSplitter);
             ditherMerger.disconnect(); ditherMerger.connect(externalGainNode); }
    }, 100);
  }
  return r;
};
```
即：整条插件链的**尾部**接到宿主的 GainNode 上（而不是 `audioContext.destination`），这样宿主音量/静音仍然生效。找不到宿主 GainNode 时（`fallbackConnect` 路径）才接 `audioContext.destination`。

### 1.3 初始化时序
1. `document_start` 装两个拦截；`document` 上挂 `play`（capture）→ 100 ms 后 `fallbackConnect(audioElement)`。
2. `click` / `keydown`（capture，once）→ `audioContext.resume()`，绕过 autoplay 限制。
3. 宿主 `createMediaElementSource` → `connect(gain)` 触发拦截 → 100 ms 后 `insertEQBeforeGain()`。
4. `insertEQBeforeGain`：`createBaseNodes()` → `createAllEQNodes()` → `initEffectsNodes()` → `initAnalyser()` → `initDynamicEQNodes()` → 断原连接 → `sourceNode.connect(dcFilterNode)` → `rebuildSignalPath()`。
5. 3 s 安全超时复位 `_interceptHasSource`；`pagehide/pageshow`（bfcache）重建全图；`visibilitychange` 暂停 dynamic EQ rAF。
6. `loadSettingsAndApply()` 向 content 发 `request-settings`（5 次 × 1 s 重试），content 回 `storage-settings`。

## 2. 主音频图（顺序即代码顺序）

```
sourceNode (MediaElementSource)
  └─► dcFilterNode        BiquadFilter 'highpass'  (enabled: cutoff 5..50 Hz, Q 0.707 | disabled: 1 Hz, Q .707)
        └─► analyserInput  AnalyserNode  fftSize 2048, smoothing .8   ← 直通节点，兼作"输入"频谱抽头
              └─► eqInputNode  GainNode 1.0
                    ├─(EQ 有效路径)─► [31 biquad 或 线性相位 FIR] ─► eqChainGain ─┐
                    └─(旁路)──────── eqBypassGain (1.0/0.0) ─────────────────────►┤
                                                                                eqOutputNode (Gain 1.0)
                    ├─► analyserOutput (AnalyserNode 2048/.8, 纯抽头，不再往下接)
                    ├─► effectsBypassGain (1.0) ─┐
                    └─► effectsNodes.clarity ────┤   ← 效果段入口（两个并行支路，做 A/B 继电器）
                                                 outputGainNode (gain = outputGain/50)
                                                   └─► loudnessMaxComp → loudnessMaxMakeupGain → limiter
                                                        └─► truePeakOversampler (WaveShaper 4x)
                                                             └─► truePeakCompressor → truePeakCeilingGain(1.0)
                                                                  └─► stereoPanner
                                                                       └─► ditherSplitter(2)
                                                                            ├─► ditherShaperL (+ditherNoiseGainL)
                                                                            └─► ditherShaperR (+ditherNoiseGainR)
                                                                                 └─► ditherMerger(2) ─► externalGainNode | destination
```
节点计数（chrome 实例）：biquad 31×5 组（stereo/left/right/mid/side）+ dcFilter + 效果段 ~14 个 biquad；DynamicsCompressor 共 7 个（dynamicEnhancer、multiband×3、loudnessMax、limiter、truePeakCompressor）；Convolver 3 个（reverb + LP×2，LP 按需创建）；Analyser 3 个；Gain 约 40 个。

## 3. 31 段 EQ
频率表（`EQ_FREQUENCIES`，ISO 1/3 oct，20 Hz–20 kHz）：

```
20 25 31.5 40 50 63 80 100 125 160 200 250 315 400 500 630 800
1000 1250 1600 2000 2500 3150 4000 5000 6300 8000 10000 12500 16000 20000
```
- 每段一个 `BiquadFilterNode`，**类型全部 `'peaking'`**（没有 shelf，没有 preamp，没有 headroom 衰减）。
- 创建：`createBiquadFilter(type, freq, q, gain)` → `n.type=type; n.frequency.value=freq; n.Q.value=q; n.gain.value=gain`。
- 增益写：`gain.setValueAtTime(clamp(gains[i], -6, +6), ctx.currentTime)`（`GAIN_MIN=-6 / GAIN_MAX=6`，UI step 0.5）。
- Q 写：`Q.setValueAtTime(clamp(q[i], 0.1, 18), t)`（默认 1.4，step 0.1）。
- **系数由浏览器按 WebAudio 规范从 (type,frequency,Q,gain) 现算**，插件不碰系数：peaking 使用 `A=10^(dBgain/40)`, `α=sin(ω0)/(2Q)`, `b0=1+αA, b1=-2cosω0, b2=1-αA, a0=1+α/A, a1=-2cosω0, a2=1-α/A`。对 shelf 类型 WebAudio 忽略 Q（本插件未用 shelf 做 EQ）。
- 无整体 preamp：正增益堆积靠下游 limiter/真峰值兜底；负增益不会提升电平整。
- 串接在 `buildStereoSignalPath`：`eqInputNode→eqNodes[0]…eqNodes[30]→eqChainGain→eqOutputNode`，另 `eqInputNode→eqBypassGain→eqOutputNode`。
- 系数更新为**整块阶跃**（`setValueAtTime`，无 `linearRampToValueAtTime`）。Chrome 每 128 样本(k-rate 感知上 ≈2.67 ms@48k)重算一次系数，快速拖动时可能有 zipper；没有实现专用斜坡。

## 4. 声道模式与 M/S 布线
`CHANNEL_MODES = ['stereo','left','right','independent']`；另布尔 `midSideEnabled`。重排入口 `rebuildSignalPath()`，优先级 **midSide > independent > left > right > stereo**。

### 4.1 stereo（默认）
`eqInputNode → eqNodes → eqChainGain → eqOutputNode`，单套 biquad 处理双声道（立体声链接，两声道相同系数）。

### 4.2 independent（左右独立）
```
eqInputNode → channelSplitter(2)
  ch0 → leftInputGain(1)  → leftEQ[0..30]  → leftOutputGain(1)  → channelMerger(0,0)
  ch1 → rightInputGain(1) → rightEQ[0..30] → rightOutputGain(1) → channelMerger(0,1)
channelMerger → eqChainGain → eqOutputNode        // 旁路：eqInputNode→eqBypassGain→eqOutputNode
```

### 4.3 mid/side（`buildMidSidePath`）
```
splitter ch0 → msEncoderL(0.5) ─┬─► msMidSumGain(1.0) ─► midEQ[0..30] ─┬─► msDecoderMidL(1.0) ─► merger(0,0)
                                │                                      └─► msDecoderMidR(1.0) ─► merger(0,1)
                                └─► msSideDiffGainL(1.0) ─► sideEQ[0..30] ─┬─► msDecoderSideL(1.0)  ─► merger(0,0)
splitter ch1 → msEncoderR(0.5) ─┬─► msMidSumGain(同上)                        └─► msDecoderSideR(-1.0) ─► merger(0,1)
                                └─► msSideDiffGainR(-1.0) ─► sideEQ(同上)
```
数学：`M = 0.5·(L+R)`，`S = 0.5·(L−R)`；解码 `L' = M' + S'`，`R' = M' − S'`（由 `msDecoderSideR.gain = −1` 实现负号）。因为编码时是 0.5 而非 1/√2，M/S 增益刻度与立体声不同（整体 −6 dB 语义），插件不做 1/√2 归一化，只在 `eqChainGain`/线性相位补偿处补。

### 4.4 left / right（单声道监听式 EQ）
```
splitter ch0 → leftInputGain → eqNodes[0..30] → leftOutputGain → merger(0,0)   // 另一路不接 → 静音
merger → eqChainGain → eqOutputNode
```
`right` 与 `left` 对称（用 ch1 / rightInputGain）。注意 left/right 模式复用 `eqNodes`，与 stereo 共用同一组 biquad 与增益数组 `currentGains`。

## 5. 线性相位模式（`linearPhaseEnabled`）

### 5.1 兼容性
`insertLinearPhaseConvolver()` 开头：`if (midSideEnabled) { console.warn('线性相位与 M/S 模式不兼容（卷积会破坏 M/S 解码），跳过线性相位插入'); return; }` —— **M/S 下线性相位是空操作**（L570 的 M/S 分支永远不可达，死代码）。

### 5.2 FIR 核生成 `generateLinearPhaseImpulse(gains)`

```js
var LINEAR_PHASE_FFT_SIZE = 4096;                 // 50 个 bin/oct 以下、48k 时 11.7 Hz/bin
for (i = 0; i <= 2048; i++) {
  freq = (i / 4096) * sampleRate;
  gainLinear = 1.0;
  for (b = 0; b < 31; b++) {
    if (gains[b] === 0) continue;
    logFreq   = log10(max(20, freq));
    logCenter = log10(EQ_FREQUENCIES[b]);
    logBW     = log10(2) / max(0.1, currentQValues[b]);   // Q 只影响带宽
    halfLogBW = logBW / 2;
    dist = (logFreq - logCenter) / halfLogBW;
    if (dist > -3 && dist < 3) {
      weight = exp(-dist*dist*2);                          // 高斯窗，±3σ 截断
      gainLinear *= pow(10, gains[b]/20 * weight);          // dB → 线性，逐段累乘
    }
  }
  real[i] = gainLinear; imag[i] = 0;
}
// 厄米对称共轭镜像 i>2048: real[i]=real[4096-i], imag[i]=-imag[4096-i] → 零相位
performIFFT(realCopy, imagCopy);                    // 自带 1/n 归一化
```
时域化（`AudioBuffer(2, 4096, sampleRate)`，两声道完全相同的实数对称核）：

```js
taperLen = min(64, floor(4096*0.01)) = 40;
for (i = 0; i < 4096; i++) {
  srcIdx = (i + 2048) % 4096;                        // 圆周移位把核中心搬到 2048
  val = realCopy[srcIdx];
  if (i < taperLen)                 val *= 0.5*(1 - cos(PI*i/taperLen));
  else if (i >= 4096-taperLen)      val *= 0.5*(1 - cos(PI*(4095-i)/taperLen));
  ch0[i] = ch1[i] = val;
}
// 同时记录 _moekoePeakAmplitude / _moekoeRMS 到 AudioBuffer 对象上（非标准属性）
```
- **延迟**：核中心在 2048 样本 → 群延迟 = **2048 samples**（44.1 k: 46.4 ms；48 k: 42.7 ms）。代码**没有**任何延迟补偿，也没有上报 latency；UI 只写"延迟略高"。
- **增益补偿**（`linearPhaseCompensationGain`）：
```js
if (hasAnyGain(|currentGains[b]|>0.01) && peakAmp > 2.0) {
  compensationGain = 1.0 / sqrt(peakAmp);
  compensationGain = max(0.85, compensationGain);   // 最多只衰减到 -1.41 dB
}
// 写入 eqChainGain，同时把 31 个 biquad 的 gain 全部 setValueAtTime(0) —— EQ 完全由 FIR 承担
```

### 5.3 插入拓扑
stereo（默认）：
```
eqInputNode.disconnect(); eqNodes[30].disconnect(); eqChainGain.disconnect(); eqBypassGain.disconnect();
eqInputNode → lpSplitter(2) → convL(ch0)/convR(ch1) → lpMerger → eqChainGain → eqOutputNode
eqInputNode → eqBypassGain → eqOutputNode           // 保留，但 eqBypassGain=0
```
`convL.normalize = false; convR.normalize = false;`（真峰值不被 ConvolverNode 的等响归一化改写）。independent 模式：`leftOutputGain→convL`、`rightOutputGain→convR`（右侧用 `rightGains` 生成第二核）。
- 更新：`updateLinearPhase()` 用 rAF 合并（`_doLinearPhaseUpdate`），每次重算核 + 补偿，一次拖动只重建一次 impulse。
- 代价：2×4096 taps 卷积，Chrome 用分块 FFT 卷积；4096 点、约 85 ms 长度，CPU 明显高于 31 biquad，且**每个声道双份**。M/S 被禁用即因卷积会破坏 `L=M+S` 的相位关系。

## 6. 23 个效果（21 个可听效果 + outputGain / stereoBalance）
`AUDIO_EFFECTS_DEFAULT` 全 0，唯 `outputGain: 50`、`stereoBalance: 50`。`EFFECTS_CATEGORIES` 分 4 组：basic（bassBoost, dynamicBass, warmth, vocalEnhance, presence, clarity, trebleBoost）、spatial（dynamicEnhance, ambiance, surround, reverb, stereoWidener, crossfeed）、professional（harmonicExciter, tubeSaturation, subHarmonic, tapeEmulation, deEsser, multibandComp）、master（loudnessMaximizer, loudnessCompensation, outputGain, stereoBalance）。

### 6.1 总表

| # | key | 节点类型 | 核心公式（v=0..100） | 链位置 |
|---|---|---|---|---|
| 1 | clarity | highshelf 8000 Q1 | `gain = v/100*12` | 串联第 1 |
| 2 | presence | peaking 4000 Q1 | `gain = v/100*10` | 串联第 2 |
| 3 | bassBoost | peaking 60 Q1.5 | `gain = v/100*12` | 串联第 3 |
| 4 | trebleBoost | highshelf 6000 Q1 | `gain = v/100*10` | 串联第 4 |
| 5 | vocalEnhance | peaking 3000 Q1.2 | `gain = v/100*8` | 串联第 5 |
| 6 | warmth | peaking 250 Q1 | `gain = v/100*8` | 串联第 6 |
| 7 | dynamicBass | lowshelf 100 Q1 | `gain = v/100*15`（固定，不随电平） | 串联第 7 |
| 8 | dynamicEnhance | GainNode + Compressor | `inGain = 1 + v/100*0.5`；`ratio = 1 + v/100*11`；`threshold = -20 + v/100*20`；knee 0；attack .01；release .3；v<=0 → ratio 1, thr 0 | 串联第 8（效果段总入口） |
| 9 | ambiance | Delay + Gain | `delay = 0.035 s`（max 0.15）；`gain = v/100*0.8` | 并联 tap |
| 10 | surround | Delay×2 + HP + Gain×2 | L delay `.025`、R delay `.045`；HP 200 Q1；`gain = v/100*0.85` | 并联 tap |
| 11 | harmonicExciter | HP 4000 + WaveShaper(4x) + Gain | `k = v/100*2`；`y = (1+k)x − k·x³`；mix `= v/100*0.5` | 并联 tap |
| 12 | subHarmonic | WaveShaper(4x) + LP 120 Q1 + Gain | `k = v/100`；`y = sign(x)·(|x|(1−k) + |x|²k)`；mix `= v/100*0.4` | 并联 tap |
| 13 | tubeSaturation | WaveShaper(4x) + Gain | `k = v/100*4`；`y = (1+k)·tanh(x(1+k)) / tanh(1+k)`；mix `= v/100*0.6` | 并联 tap |
| 14 | multibandComp | LP300 Q.7 / BP1000 Q.5 / HP3000 Q.7 → Comp×3 → Gain×3 | `thr = -20 + c*10`，`ratio = 1 + c*4`，`c=v/100`；`makeupGain = c*0.5`（线性，不是 dB）；attack .01/.005/.001，release .1/.05/.05 | 并联 tap |
| 15 | tapeEmulation | WaveShaper(4x) + 2 shelf + Gain | `k = v/100*3`；`y = x + k*0.15*(sin(πx) − x)`；lowshelf 80 `+v/100*3 dB`；highshelf 10k `−v/100*3 dB`；mix `= v/100*0.5` | 并联 tap |
| 16 | crossfeed | Splitter/Merger + Delay×2 + LP 2000 Q.7 + Gain×2 | `delay = 0.00025 s`；`gain = v/100*0.35`；L→R、R→L 交叉 | 串联（并联矩阵） |
| 17 | stereoWidener | Splitter/Merger + Gain×4 | `w = 1 + v/100*0.5`；`LL = RR = (1+w)/2`；`LR = RL = (1−w)/2` | 串联 |
| 18 | loudnessCompensation | lowshelf 200 + highshelf 6000 | `lowGain = v/100*15 dB`；`highGain = v/100*10 dB` | 串联 |
| 19 | deEsser | peaking 6500 Q2 | `gain = −(v/100)*12 dB`（静态挖坑，无检测） | 串联 |
| 20 | outputGain | GainNode | `gain = v/50`（50 = 单位增益 = 0 dB） | 串联 |
| 21 | loudnessMaximizer | Compressor + Makeup Gain | v<=0 → thr 0, ratio 1；否则 `thr = −10 − v/100*20`，`ratio = 1 + v/100*7`；knee 0，attack .005，release .05；`makeup = 10^((v/100*6)/20)` | 串联（母带） |
| 22 | stereoBalance | StereoPannerNode | `pan = (v−50)/50`（等功率声像律） | TP 之后 |
| 23 | reverb | Convolver + Gain | 2 s 指数衰减 IR（见 6.2）；`gain = v/100*0.5`；**从 effectsMixGain 取信号**，直连 outputGainNode | 并联支路 |

### 6.2 各曲线/IR 的生成公式（逐字）
**Waveshaper 曲线通用骨架**：`samples = 44100; for i: x = (i*2)/samples − 1; curve[i] = f(x)`，`Float32Array(44100)`，`oversample='4x'`。

```js
// harmonicExciter  (L686)
k = amount/100*2;      y = (1+k)*x - k*x*x*x;
// subHarmonic  (L698)
k = amount/100;        s = Math.sign(x); a = Math.abs(x);
y = s * (a*(1-k) + a*a*k);
// tubeSaturation  (L714)
k = amount/100*4;      y = (1+k)*Math.tanh(x*(1+k)) / Math.tanh(1+k);
// tapeEmulation  (L726)
k = amount/100*3;      y = x + k*0.15*(Math.sin(Math.PI*x) - x);
```
**Reverb IR（`createReverbImpulse`, L740）**：
```js
length = 2 s * sampleRate;  buffer = createBuffer(2, length, sampleRate);
for (i = 0; i < length; i++) {
  decay = Math.exp(-3 * i / length);                 // T60 ≈ 2 s 处 -3 nepers ≈ -26 dB
  noise = (REVERB_SEED_VALUES[i % 32] * 2 - 1);      // 32 个固定伪随机数 → 每次启动 IR 完全相同
  data[i] = noise * decay;                           // 两声道同数据（伪立体声）
}
```
`REVERB_SEED_VALUES` 是 32 个硬编码常数（0.327 … 0.012），因此混响无随机性、可复现。
该 IR 交给默认 `normalize=true` 的 `ConvolverNode`：浏览器会先按等功率归一化缩放卷积核
（Chromium：`10^(-58/20) * 44100/sampleRate / RMS`），插件从未对混响节点关闭归一化。
**真峰值软削波曲线（`createTruePeakCurve(threshold, ceiling)`, L252）**：
```js
size = 65536; thr = 10**(threshold/20); ceil = 10**(ceiling/20); range = 1 - thr;
if (range <= 0) → 恒等曲线;
for i: x = (i/(size-1))*2 - 1; ax = |x|;
  if (ax <= thr) y = x;
  else {
    t = min(1, (ax - thr)/range);
    h00 = 2t³ - 3t² + 1; h10 = t³ - 2t² + t; h01 = -2t³ + 3t²;   // Hermite 基
    shaped = thr*h00 + range*h10 + ceil*h01;
    y = sign(x) * min(shaped, ceil);                              // ceiling 硬顶
  }
```
在 `thr` 处值/一阶导均连续（C1），在 `ceil` 处斜率为 0。
**Dither 量化曲线（`createDitherCurve(bits, noiseShaping)`, L232）**：
```js
size = 65536; steps = 2**bits - 1; half = steps/2;
for i: x = (i/(size-1))*2 - 1;
  q = Math.round(x*half)/half;
  if (noiseShaping) q = q*0.9999 + x*0.0001;      // 只是 0.01% 残差直通，不是误差反馈
  curve[i] = q;                                   // 中平型（mid-tread）量化
```
**Dither 噪声（`createDitherNoiseBuffer`, L214）**：2 ch、2 s、`lsb = 1/2^(bits-1)`，`data[i] = (r1 + r2)*lsb*0.5`（r1,r2 ~ U[−1,1] → TPDF，峰峰值 ±1 LSB）。噪声源 `loop=true` **常驻运行**，靠 `ditherNoiseGainL/R.gain` 开关（开启时 `lsb*0.5`）。噪声与前级信号在 `ditherShaper` 的输入端相加（GainNode 多输入自动求和），所以噪声也经过同一量化曲线。

### 6.3 效果段接线的三个非常规点
1. **`effectsMixGain` 不是干湿比，而是"求和总线"**：`dynamicEnhancer → effectsMixGain`（干路）与 7 个并联 tap 同时进入，mix=1 时干路 100% 通过并叠加各 tap。所以 ambiance/surround 等本质是"叠加"而非"混合"，`effectsMixGain` 只是效果段总闸。
2. **效果段是硬 A/B 继电器**：`hasActiveEffects = effectsEnabled && ∃k: currentEffects[k] !== AUDIO_EFFECTS_DEFAULT[k]`；真则 `effectsBypassGain=0 / effectsMixGain=1`，假则 `1 / 0`。因此**只要有一个效果非默认值，整段效果链（含 outputGain、stereoBalance、loudnessCompensation、deEsser、reverb）全部接入且干路增益仍为 1**；关掉时这些也一起被绕过——`outputGain` 与 `stereoBalance` 因此"失效"。
3. `loudnessMaximizer` 位于 `outputGainNode` 之后、`limiter` 之前，属于**效果段之外**的母带段；`effectsEnabled=false` 时 `tryApplySettings` 强制把它按 0 应用（`thr 0 / ratio 1`），避免预设里的 maximizer 引发压缩噪声。

## 7. 动态 EQ（31 band 侧链压缩）
配置：`DYNAMIC_EQ_DEFAULT = {enabled:false, threshold:-30, ratio:6, attack:0.02, release:0.15}`；UI 范围 threshold −60..0、ratio 1..20 step 0.5、attack .001..0.1 step .001、release .01..1 step .01。
**检测**：`dynamicEQAnalyser`（fftSize **4096**, smoothingTimeConstant **0.6**, `getFloatFrequencyData`）接在 **`eqOutputNode`**（即 EQ 之后、效果段之前，闭环绕自己）。
**循环**：`requestAnimationFrame`，节流 `updateInterval = 1000/30`（≈30 Hz）；`audioContext.state==='suspended'` 时退出循环等 `watchAudioContextState` 重启；`visibilitychange` 亦停。
**判决与应用**（L1621-1645 原文逻辑）：
```js
binSize   = sampleRate / 4096;                       // 48k → 11.72 Hz/bin
centerBin = Math.round(EQ_FREQUENCIES[b] / binSize); // 只看中心那一个 bin，不取邻域
levelDB   = freqData[centerBin];                     // Float32 dB，未做 A 计权
baseGain  = currentGains[b];                         // 注意：永远取 stereo 的 currentGains
if (levelDB > dynamicEQConfig.threshold) {
  overDB      = levelDB - threshold;
  reductionDB = overDB * (ratio - 1) / ratio;         // 标准 downward compressor 的增益缩减
  target = Math.max(-40, baseGain - reductionDB);     // 减益下限 -40 dB
} else target = baseGain;
// 应用到"当前活动的 biquad 集合"：midSide→{mid,side}；independent→{left,right}；否则 {stereo}
nodes[b].gain.setTargetAtTime(target, currentTime, 0.03);   // 一阶平滑，τ = 0.03 s ≈ 95% 需 90 ms
```
**必须复刻的缺陷/事实**：
- `attack` / `release` 字段被读取但**完全不参与**任何计算；平滑恒为 τ=0.03 s。
- 基准增益恒为 `currentGains[b]`：independent 模式下左右声道共用同一 base（左/右面板各自的增益被忽略）；M/S 模式同理（midGains/sideGains 被忽略）。
- 检测点在 EQ 之后 → 增益提升会把电平推高、再触发更多压缩（自反馈），形成"呼吸"；检测只用单个 FFT bin，跳变可见。
- `initDynamicEQNodes()` 创建的 31 个 `dynamicEQGainNodes` **从未插入任何图**（死节点）。
- 关闭时 `stopDynamicEQLoop()` 会把 31 段 gain 重置为 `currentGains`（线性相位开启时不重置，避免覆盖 FIR 归零）。

## 8. 母带段细节（limiter / TP / dither / 声像 / 电平）

### 8.1 limiter
`LIMITER_DEFAULT`（constants.js，运行时生效）= `{threshold:-3, knee:10, ratio:8, attack:0.005, release:0.5}`。**inject.js / background.js 的兜底常量是 `{knee:0, ratio:4, release:0.15}`**——`shared/constants.js` 先加载，故正常路径用 10/8/0.5；若 constants 加载失败则静默改变行为（重建时不要抄兜底值）。

### 8.2 真峰值限幅（`applyTruePeakConfig`）
```js
enabled  = cfg.enabled !== false;                    // undefined → 视为 true
thr/ceil 钳制: -12 ≤ x ≤ 0; 若 thr > ceil → thr = ceil;
enabled: oversampler.curve = createTruePeakCurve(thr, ceil); oversample = '4x';
         compressor: threshold = thr, knee = 0, ratio = 20, attack = .001, release = cfg.release;
         truePeakCeilingGain.gain = 1.0;             // 天花板只由曲线保证，不用增益
disabled: curve = null; oversample = 'none'; ratio = 1; threshold = 0; ceilingGain = 1;
```
链序：`limiter → oversampler(WS 4x) → compressor → ceilingGain(1.0) → stereoPanner`。这里"4x 过采样"只来自 `WaveShaperNode.oversample='4x'`（浏览器内部升采样→削波→降采样），压缩器本身仍在原采样率。

### 8.3 dither
`DITHER_DEFAULT = {enabled:false, targetBits:16, noiseShaping:true}`。注意 `applyDitherConfig` 用 `enabled = ditherConfig.enabled !== false`，所以**字段缺失 = 开启**——与常量默认值相反，是易踩的坑。目标位深 UI 8..24。

### 8.4 声像 / 输出
`stereoPanner.pan = clamp((stereoBalance−50)/50, −1, 1)`，`StereoPannerNode` 等功率：`L = cos((pan+1)π/4)`，`R = sin((pan+1)π/4)`。`outputGain` 在效果段内（`outputGainNode.gain = outputGain/50`），因此它同时驱动 limiter/TP 的进入电平。
**电平表 / 削波指示：不存在**。全仓 grep 无 `clip`、`meter`、`levelMeter` 之类实现；频谱是唯一可视化。

## 9. 参考曲线（referenceProfile）
- 捕获 `captureReferenceProfile()`：连续 **250 帧** `requestAnimationFrame` 读取 `analyserOutput.getFloatFrequencyData()`，跳过 `!isFinite` 与 `-Infinity`，逐 bin 平均 → `{sampleRate, fftSize, frequencyData:Array, timestamp, frameCount}`；无有效帧则回 `error:'no_valid_audio'`。
- 匹配 `matchReferenceProfile()`：取 **30 帧**平均（`sampleRate`/`fftSize` 必须与参考一致，否则 `error:'sample_rate_mismatch'`），逐段在 `centerBin ± 2` 平均，`diff = ref − cur`，`gain = clamp(diff*0.5, ±6)`，写入 `setEQGains`。
- 存储：随 settings 存 `referenceProfile`（21 键之一，默认 `null`）。清除即置 null。

## 10. 死代码 / 未实现（重建时不要"补全"成现有行为）

| 名称 | 位置 | 状态 |
|---|---|---|
| `LOUDNESS_BOOST_TABLE`（11 行 freq/lowBoost/midBoost/highBoost） | constants.js | **0 引用**，纯装饰 |
| `MULTIBAND_COMPRESSOR_PRO_DEFAULT` + `multibandCompProConfig` + `multibandProNodes` | constants / inject | 未接线，实际 multiband 是 3 段 3 biquad |
| `AUTO_EQ_DEFAULT`（targetCurve/smoothing/perceptualWeighting/maxGainDB/matchIterations） | constants.js | **没有 AUTO EQ 实现**；harman/diffuse/flat/custom 目标曲线、平滑、感知加权、迭代全部不存在（仅"预设名 harmanTarget"提供曲线） |
| `dynamicEQGainNodes[31]` | inject L1550 附近 | 创建但未插入图 |
| 线性相位 M/S 分支（L570-626） | inject | 被 L550 提前 return，永不执行 |
| `saveSettings()`（MAIN 侧） | inject L2410 附近 | **空函数**，注释写明设置由 content 侧落盘 |
| `LIMITER_DEFAULT` 兜底常量 | inject/background | 与 constants.js 不一致（见 8.1） |

## 11. 设置状态模型
`DEFAULT_SETTINGS`（21 键，注意有 6 个 `null` 槽位需在应用前展开：effects / dynamicEQ / referenceProfile / dcFilter / dither / truePeakLimiter）：
```js
{ enabled:true, gains:Array(31).fill(0), qValues:Array(31).fill(1.4), preset:'flat',
  pluginDisabled:false, effects:null, effectsEnabled:true, channelMode:'stereo',
  leftGains:Array(31).fill(0), rightGains:Array(31).fill(0),
  leftQValues:Array(31).fill(1.4), rightQValues:Array(31).fill(1.4),
  dynamicEQ:null, midSideEnabled:false, midGains:Array(31).fill(0), sideGains:Array(31).fill(0),
  linearPhaseEnabled:false, referenceProfile:null, dcFilter:null, dither:null, truePeakLimiter:null }
```
`null` → 展开为对应 DEFAULT：`AUDIO_EFFECTS_DEFAULT` / `DYNAMIC_EQ_DEFAULT` / `DC_FILTER_DEFAULT` / `DITHER_DEFAULT` / `TRUE_PEAK_LIMITER_DEFAULT`。
其它默认：`DC_FILTER_DEFAULT {enabled:true, cutoffFreq:20, Q:0.707}`；`TRUE_PEAK_LIMITER_DEFAULT {enabled:true, threshold:-1.0, ceiling:-0.5, release:0.1, oversample:4}`；`DITHER_DEFAULT {enabled:false, targetBits:16, noiseShaping:true}`。
**存储**：`chrome.storage.local`，键 `eqSettings`（整份 settings）与 `eqCustomPresets`（数组）。MAIN 侧 `saveSettings()` 是空函数；落盘只由 content 的 `saveSettingsToStorage()` 触发（debounce 100 ms，增益/Q 滑动另加 300 ms debounce），经 background `save-settings` 写入。
**迁移**：`migrateFromLocalStorage()` 仅在 storage 为空时运行，把**页面 localStorage** 的旧键 `__moekoe_eq_settings`、`__moekoe_eq_custom_presets` 搬进 `chrome.storage.local` 并删除。localStorage 读失败时退化为 `chrome.scripting.executeScript` 注入所有 http/https/file 标签页去读并清理。`onInstalled` 触发迁移并确保默认值落盘；`onStartup` 为空。
**校验**：background `getSettings()` 对 5 个 31 长度数组逐一判长，不合法就回退默认；`applySettingsFromStorage` 在 MAIN 侧再做一遍同样的判长与默认合并。`loadSettingsFromStorage()` 失败时不写 `currentSettings`（避免默认值覆盖磁盘），只发 `get-state`。

## 12. 预设与分享码

### 12.1 内置预设（`EQ_PRESETS`，35 个）
键 → 名：`flat 平坦`、`rock 摇滚`、`classical 古典`、`pop 流行`、`jazz 爵士`、`bass 低音增强`、`treble 高音增强`、`vocal 人声`、`fengxue 仿：风雪调音`、`ultimate 极致听感`、`harmankardon 醇美空间`、`harmanTarget 哈基米曲线`、`studioReference 母带处理`、`vinylWarmth 黑胶温暖`、`hiResDetail Hi-Res解析`、`liveConcert 演唱会近场`、`immersivePanorama 沉浸全景`、`masterMonitor 大师监听`、`edm 电子舞曲`、`hiphop 嘻哈说唱`、`acousticFolk 民谣原声`、`podcast 播客有声书`、`cinema 影院模式`、`lofiChill Lo-Fi休闲`、`metal 金属硬核`、`asmrSleep ASMR助眠`、`workout 运动`、`pianoClassical 古典钢琴`、`deepBass 澎湃重低音`、`transparentFull 通透饱满`、`mainstreamPop 华语流行`、`westernPop 欧美流行`、`rnbSoul R&B律动`、`vastSoundstage 声场`、`sweetVocal 派大星`。
形状：`{ name, gains[31], effects? }` —— **不含 qValues**（应用时若非自定义预设则 `qValues = Array(31).fill(1.4)`），不含声道/M/S/dynamic EQ/dither 等。少数预设带 `effects` 覆盖。
**应用语义（后台 `apply-preset`）**：
```js
settings.gains = preset.gains.slice();
settings.qValues = preset.qValues ? preset.qValues.slice() : Array(31).fill(1.4);
settings.effects = Object.assign({}, AUDIO_EFFECTS_DEFAULT, preset.effects || {});
settings.effectsEnabled = preset.effects ? true : false;   // 无 effects 的预设 → 关掉整个效果段
```
MAIN 侧 `applyPreset` 另把 `preset` 名写入 `currentPreset`；名字以 `custom_` 开头时必须携带 `presetData`（从 DOM 的 `data-preset-data` 反序列化）。

### 12.2 自定义预设 CRUD
对象：`{ id:'custom_'+Date.now(), name, gains[31], qValues[31], effects }` —— **只带这三类数据**，导出/保存都不含声道、M/S、dynamic EQ、dither、TP、DC。CRUD 动作：`save-custom-preset`（push，重名报 `预设名称"X"已存在，请使用其他名称`）、`update-custom-preset`（按 `id` 替换）、`delete-custom-preset`（按 `presetId` 过滤，UI 先 confirm `确定删除预设"X"？`）、`get-custom-presets`。`reset-plugin` 会 `saveCustomPresets([])` 清空自定义集。

### 12.3 分享码（`MEQ:` + 版本 + `:` + LZString base64）

```js
code = 'MEQ:' + '2.0' + ':' + LZString.compressToBase64(JSON.stringify(payload));
// 实际形如  MEQ:2.0:NoIgLgDgFgRg...   （LZString 自有格式 + Base64 字母表，不是 deflate）
```
`payload` = `{ v:'2.0', ...按 10 个可选分组勾选后裁剪 }`：

| 分组 | 字段 | 备注 |
|---|---|---|
| eq | `gains[31], qValues[31]` | |
| effects | `effects{23}, effectsEnabled` | `effectsEnabled = settings.effectsEnabled !== false` |
| dynamicEQ | `dynamicEQ{enabled,threshold,ratio,attack,release}` | |
| channelMode | `channelMode, leftGains, rightGains, leftQValues, rightQValues` | 四数组 |
| midSide | `midSideEnabled, midGains, sideGains` | `midSideEnabled = ... || false` |
| linearPhase | `linearPhaseEnabled` | `|| false` |
| preset | `preset` | `|| 'flat'` |
| dcFilter | `dcFilter` | `|| null` |
| dither | `dither` | `|| null` |
| truePeak | `truePeakLimiter` | `|| null` |
解码顺序与错误串（逐字）：`无效的分享码（前缀错误）` → `无效的分享码（缺少版本号）` → `不支持的分享码版本：<v>（当前支持 v2.0）`（`SUPPORTED_SHARE_CODE_VERSIONS=['2.0']`）→ `分享码解压失败：<msg>` / 空串则 `分享码解压失败（数据损坏）` → `分享码 JSON 解析失败：<msg>`。成功后 `payload.v` 被**码里的版本字符串覆盖**。
净化规则：`_sanitizeNumberArray(arr,len,min,max)` 要求数组、长度**恰好 31**、每项 `isFinite`，否则整个字段判 null；数值逐项 clamp。`_sanitizeEffects` 从默认表出发，丢弃未知键与非数字，clamp 0..100（其内部算的 `max` 变量未使用）。`_sanitizeDynamicEQ` 合并默认：`threshold −60..0`、`ratio 1..20`、`attack 0..1`、`release 0..2`。导入后 `sendToMain('apply-settings')` + 立即落盘。

## 13. UX 控件清单
入口按钮：宿主工具栏 `.extra-controls` 内插入 `button#moekoe-eq-btn.extra-btn.moekoe-eq-btn`（4 竖条 SVG，`title="均衡器"`），点击开合面板；`MutationObserver` 每 500 ms 补插；`window.__MOEKOE_EQ_PANEL__ = {openPanel, closePanel, showPanel}` 供外部调用。面板：`#moekoe-eq-panel`，820 px，固定居中，`box-shadow` 深色玻璃；隐藏窗口（桌面歌词 / MV）**不注入**。

| 区域 | 控件 | 行为 |
|---|---|---|
| 头部 | `#eq-status-dot/#eq-status-text` | `等待连接` / `EQ运行中` / `EQ已关闭` |
| | `#eq-toggle-btn` | `开关EQ` → `关闭EQ`/`开启EQ`/`已禁用` |
| | `#eq-reset-btn` `#eq-share-btn` `#eq-help-btn` `#eq-close-btn` | 重置 / 分享·导入 / 帮助弹窗 / 关闭 |
| 标签 | `.eq-tab[data-tab=eq|effects|advanced]` | 均衡器 / 音效增强 / 高级功能，整块 `renderTabContent()` 重绘 |
| EQ | `canvas#moekoe-eq-spectrum` | 120 px 高，64 根对数条 + 31 点绿色响应曲线（见 13.1） |
| | 预设按钮行 | 35 内置 + 自定义（`data-preset=custom_<id>`，带 ✕ 删除）+ `+ 保存预设` |
| | 31 × `.eq-band` | 竖直 `range` −6..6 step .5（`writing-mode:vertical-lr;direction:rtl`）+ 数值 `toFixed(1)` + `number` Q 输入 .1..18 step .1 + 频率标签（1000→`1k`，−45° 旋转） |
| | 提示 | `双击滑杆归零 | Q值可调`；independent 时显示 `当前编辑：左声道/右声道` |
| 音效 | `#eq-effects-toggle` + 4 分类 × 23 滑杆 | 每行标签 `title=EFFECTS_INFO.desc`（`cursor:help`）、`range 0..max`、右侧数值；`重置音效` |
| 高级 | 声道模式 `select` + 左右编辑目标按钮 | `stereo/left/right/independent` |
| | 动态 EQ | 开关 + 阈值/比率/启动/释放 4 滑杆 |
| | 中侧链 | 开关 + `mid-boost`/`side-boost` 两滑杆（−6..6，显示 31 段均值，写全部 31 段同值） |
| | 线性相位 | 开关 + 文案 `使用FIR滤波器实现零相位偏移，延迟略高但音质更纯净` |
| | 响度补偿 | `0..100`（标题 `响度补偿 (Fletcher-Munson)`） |
| | 参考曲线 | 捕获 / 匹配（无参考时禁用）/ 清除 + 状态 `无参考`/`已有参考` |
| | Dither | 开关 + 位深 8..24 + 噪声整形开关 |
| | 真峰值 | 阈值 −6..0 / 天花板 −3..0（step .1，UI 双向互钳 thr≤ceil）/ 释放 .01..0.5 |
| | DC 滤波 | 开关 + cutoff 5..50 Hz + Q |

### 13.1 频谱/曲线绘制（可直接照抄的数值）
```js
canvas.width  = offsetWidth  * devicePixelRatio;  ctx.scale(dpr, dpr);
每 2 帧请求一次 get-spectrum（≈30 Hz）；面板关闭即 cancelAnimationFrame。
bars = 64; barWidth = w/64 - 1; f 从 20 Hz 指数分布到 min(20000, sampleRate/2);
bin  = round(f / nyquist * binCount);  value = mean(freqData[binLow..binHigh]) / 255;
fillRect(i*(barWidth+1), h - value*h, barWidth, value*h);
layer1 输入 fill 'rgba(90,159,212,0.2)'    layer2 输出 fill 'rgba(90,159,212,0.5)'
响应曲线 stroke 'rgba(126,200,123,0.8)' lineWidth 1.5：
  x = (log10(f)-log10(20)) / (log10(20000)-log10(20)) * w;
  y = h/2 - (gain / 6) * (h/2);          // GAIN_MAX = 6
```
analyser 配置：输入/输出 `fftSize 2048`、`smoothingTimeConstant 0.8`、`Uint8Array(1024)`；动态 EQ 用 `4096 / 0.6 / Float32`。

### 13.2 手势 / 键盘 / i18n
- 增益滑杆 `input`：写数组 + `sendToMainRaf('set-gain', {index,gain}, 'set-gain-'+idx)`（每段独立 rAF 合并）；independent 模式改发 `set-channel-gains`（整条 31 数组）。随后 `debounce('save-gains',300)`。
- **双击滑杆 = 归零**（立即 `sendToMain`，不走 rAF，数值显示 `0.0`）。
- Q：`change` 事件，`parseFloat` → NaN 兜 1.4 → clamp .1..18 → `toFixed(1)`，发 `set-q-value`。independent 模式下 Q 消息**不带声道**，MAIN 的 `setQValue` 同时写左右两套（已知不一致）。
- **没有**滚轮调增益、**没有**快捷键（manifest 无 `commands`；keydown 仅用于弹窗 Enter/Escape 与音频 autoplay resume）、**没有** A/B 对比、**没有** undo/redo（`重置` 只回默认）。
- i18n：无框架，中文硬编码；帮助弹窗（`help modal`）逐条说明 31 段/±6 dB/Q/分享码/线性相位代价。

## 14. 消息协议
**content → MAIN（`window.postMessage`，type + data）**：`toggle-eq{enabled}`、`set-gain{index,gain}`、`set-gains{gains}`、`set-q-value{index,q}`、`set-q-values{qValues}`、`apply-preset{preset,presetData}`、`reset-eq`、`reset-plugin`、`plugin-disabled{disabled}`、`get-state`、`set-effect{effect,value}`、`toggle-effects{enabled}`、`reset-effects`、`set-channel-mode{channelMode}`、`set-channel-gains{channel,gains}`、`toggle-mid-side{enabled}`、`toggle-linear-phase{enabled}`、`set-dynamic-eq{dynamicEQ}`、`set-dither{dither}`、`set-true-peak{truePeakLimiter}`、`set-dc-filter{dcFilter}`、`capture-reference`、`match-reference`、`clear-reference`、`get-spectrum`、`storage-settings{settings}`、`apply-settings{settings}`。除 `reset-plugin` / `plugin-disabled` / `get-state` 外，全部在 `if (!pluginDisabled)` 内。
**MAIN → content**：`state-change{data,version}`、`state-response{data,version}`（MAIN 每 3 s 重播一次全量状态）、`spectrum-response{freqData,outputFreqData?,sampleRate,fftSize}`、`error{errorType,message,details}`、`capture-reference-complete{success,error}`、`match-reference-complete{success,error}`、`compatibility-warning{type,message}`。content 侧有 `lastStateVersion` 单调守卫、`PANEL_LOAD_GRACE_PERIOD` 与"预设切换后 1 s 内不接受 preset 字段"两道防抖，避免面板打开瞬间被旧状态回写。
**popup → background**：`get-settings`、`save-settings`、`toggle-eq`、`toggle-plugin-disabled`、`reset-plugin`、`reset-eq`、`apply-preset`、`get-presets`、`open-panel`、`get-frequencies`、`set-effect`、`toggle-effects`、`reset-effects`、`get-custom-presets`、`save-custom-preset`、`update-custom-preset`、`delete-custom-preset`、`set-channel-mode`、`set-dynamic-eq`、`toggle-mid-side`、`toggle-linear-phase`、`set-q-values`、`set-reference-profile`；未知 action 回 `{success:false,error:'Unknown action'}`。
**background → 所有标签页**：`broadcastMessage` 先 `tabs.query({url:['http://*/*','https://*/*','file://*/*']})`，逐页 `tabs.sendMessage(msg)`（try/catch），消息带 `source: MSG_SRC.BACKGROUND`。用于 `open-panel`、`toggle-eq`、`reset-plugin` 等需要跨窗口同步的场景。

## 15. Rust 重建映射与坑位
**DSP 映射**：① 31 biquad 直接照抄 WebAudio 的 RBJ 变体（`peaking` 的 Q 是线性 Q；`lowshelf/highshelf` 的 Q 被规范忽略，本插件也没用 shelf 做 EQ）；系数每块（128 样本）重算一次即可对齐感知。② 线性相位：预计算 4096-tap 实数对称核（同上式），用 512 点分块 FFT 卷积 + 2048 样本延迟线；两声道各一份核。③ Convolver（reverb）：2048-tap 内直接卷积或统一做分块卷积，2 s IR 只在启动时生成一次。④ `waveshaper`：4x 过采样建议 polyphase 半带插值（Chrome 的核不可考，听感差异主要在混叠）。⑤ `DynamicsCompressor`：按 WebAudio 规范实现——dB 域增益计算机 + 软拐点 `knee` 三次插值 + 攻击/释放在**线性增益**上的一阶平滑，`ratio` 上限 20。⑥ `StereoPanner`：等功率。⑦ `setTargetAtTime`：`y[n] = target + (y[n-1]-target)*exp(-1/(τ*fs))`，动态 EQ 的 τ=0.03 s 必须一致。
**状态映射**：settings JSON 可直接沿用（21 键 + 5 个默认对象），TUI 用同一份 schema 序列化即可与浏览器插件互通；分享码需要移植 lz-string 的 `compressToBase64/decompressFromBase64`（自有 LZ 变体 + Base64 字母表，**不要**换成 deflate，否则与现有分享码不互通）。
**坑位（按踩坑概率排序）**：
1. `effectsMixGain` 是求和总线，不是干湿比；把效果当"wet/dry 混合"实现会得到完全不同（更小）的听感。
2. 效果段是继电器：任一效果非默认 → 整段（含 outputGain / balance / loudnessComp / deEsser / reverb）一起接入；全默认 → 全部绕过。
3. 线性相位只在非 M/S 生效，且把 31 个 biquad 增益清零、把 `eqChainGain` 变成补偿增益；旁路支路仍接但增益 0。
4. 线性相位补偿只在 `peakAmp > 2.0` 时生效且下限 0.85——大提升时补偿不足，会明显变响（有意为之）。
5. 动态 EQ 的 attack/release 是装饰字段；平滑固定 0.03 s，基准增益永远取 stereo 的 `currentGains`。
6. `applyDitherConfig` 的 `enabled = cfg.enabled !== false` 与 `DITHER_DEFAULT.enabled=false` 冲突：字段缺失=开。
7. `LIMITER_DEFAULT` 有两套值（10/8/0.5 vs 0/4/0.15），只有 constants.js 那份生效。
8. 真峰值天花板不用增益实现，只靠 65536 点软削波曲线 + ratio 20 压缩器；ceilingGain 恒 1.0。
9. multiband 是 3 个独立 biquad（LP300/BP1000/HP3000）而非 LR4 分频，三段相加**不平坦**，且"makeup"是线性 `c*0.5`（≈ −6 dB 起步），为刻意留 headroom。
10. deEsser 是静态 6.5 kHz 挖坑（无侧链检测），不是真正的齿音压缩器。
11. 所有 biquad 参数用 `setValueAtTime`（阶跃）；只有动态 EQ 用 `setTargetAtTime`。照抄时若加了斜坡，瞬态听感会变软。
12. 输出终点不是 `destination` 而是宿主 GainNode（拦截所得）；重建时若直连 destination 会绕过宿主音量。