# Gienah Server 双板控制与诊断

Server 继续使用已有的 HTTP 登录、首次修改默认密码、Cookie 会话和 CSRF 校验。ESP8266 单独运行时，原访问统计、LED、Wi-Fi、诊断和 OTA 接口保持可用。

配对设备通过 MQTT 提供 `panel/telemetry`、`panel/history`、`link/metrics`、`link/events` 和 `ack`。设备 ID、网关启动 ID 和 MQTT 连接代数必须匹配。亮度命令从 HTTP 生成，先保存数据库记录，再仅发送给当前有效网关。配对网关在发布 `panelLink: true` 的在线状态后，所有控制命令只允许由鉴权后的 Server API 发出。已配对设备重连或状态缺失时保持保护。未配对网关可在发布在线状态后接收外部 MQTT 非 retained 的原有管理命令，兼容旧固件未携带 `panelLink` 字段的情况。未知类型、重复字段、未知字段和配对亮度命令不能通过外部 MQTT 控制写入。配对数据及回执不接受 retained 消息。同一网关启动期间，会话号严格递增。STM32 备份域掉电后即使启动 ID 复用，仍可凭新的会话号重新接入。旧会话的遥测或回执不能使旧身份重新在线。面板遥测超过 4 秒或会话失联时暂停控制并保留最后有效读数。等待 6 秒仍未收到对应回执，或关联连接/会话中断后，命令标记为 UNKNOWN。已确认、拒绝和结果未确认的命令均不会自动重新下发。

## 重启和会话

Server 在收到 Ctrl+C 或 Unix SIGTERM 后停止接收新请求，通知 SSE 和 MQTT 连接退出。尚未结束的 HTTP 连接有 2 秒清理时间。测试覆盖保留 SSE 的浏览器、半开 MQTT 连接和未完成的上传。

`GIENAH_AUTH_STORE` 默认使用 `./data/auth.json`。原有凭证兼容。持久化启用时最多保留 64 个会话的令牌摘要和有效期，重启不延长原有 1 小时期限。首次升级后旧进程的内存登录无法恢复，需要重新登录一次。退出会撤销对应会话，改密只保留发起变更的会话。认证文件损坏时拒绝以默认密码覆盖。将此变量设为空字符串只用内存，重启后需要再次登录。ESP8266 控制台独立认证。

## HTTP 数据

在设备路径 `/api/devices/{deviceId}` 下，登录后可查询 `/panel`、`/panel/history`、`/panel/commands`、`/panel/vision`、`/link` 和 `/link/events`。分钟聚合历史另由 `/panel/history/minute` 提供。其中 `/panel/vision` 将网关经 MQTT `panel/vision` 上报的 10 个条带拼接为完整 `80×60 RGB332` Base64 帧并返回识别框、身份与模板人数；`POST /panel/vision` 可下发 `{"op":"recog"|"detect"|"idle"|"enroll"|"clear","arg":1}` 调度指令。

通过 POST `/panel/brightness` 提交 `{"value":60}`。HTTP 202 返回命令记录，最终执行结果单独查询。页面可附上本次显示的身份 `{"value":60,"expectedIdentity":{"gatewayBoot":42,"panelBoot":76,"session":3}}`。Server 在创建命令前校验该身份是否仍对应当前可控制的面板会话；过期或无法确认时返回 HTTP 409，提示刷新确认，且不创建命令或发送 MQTT。若提供身份，三项均须为完整无符号 32 位整数，不能传 null、缺失或额外字段。省略该字段仍支持原调用方式。原 `/commands` 继续展示 ESP8266 管理命令。串口事件和配对命令按数据库 ID 从新到旧分页，支持 `limit` 和 `before`，每页最多 500 条。日志还支持 `source`、`direction`、`level`、`kind`、`commandId` 精确筛选。

分钟历史采用 UTC 分钟起点，并按网关启动 ID、面板启动 ID 和会话分别聚合。每条记录包含 `bucketStart`、`firstReceivedAt`、`lastReceivedAt`、`gatewayBoot`、`panelBoot`、`session`、`sampleCount`、`gapCount`、`watchdogFailures` 和每项测量的统计。相同会话连续读取同一个面板 tick 时，短历史仍保留报告，分钟聚合只计一次实际观测。离线、过期和重启产生的断采记录计入 `gapCount`，无样本时统计值为 null。

亮度、光照、双温、堆已用量、堆总量和任务数分别提供 `{count,min,max,avg}`，六轴分别为三个对应统计值的数组。单位沿用原始采样，温度为百分之一摄氏度、加速度为 mg、角速度为 mdps。无效/缺失数据不参与平均，平均值可为小数。分钟历史按 `bucketStart`、短历史按 `sampledAt` 倒序，时间相同时按行 ID 倒序。两者使用相同的 `limit` 和 `before` 规则，下一页直接传回 `nextBefore`。补传行的 ID 较大也可能排在旧时间点。图表可按 `bucketStart` 排序，相同分钟内的不同会话仍是独立记录。

现有 SSE `iot-update` 新增 `panel`、`panel-history`、`link`、`link-events`、`panel-command` 和 `vision` 通知。数据新旧依据真实采样时间和当前连接。通信告警包括面板不可达、低堆内存、看门狗、接收溢出、CRC 异常、日志丢失、近期 CRC 异常记录集中出现和连续命令未确认。

`gatewayOnline` 表示 Broker 仍持有 MQTT 会话。`gatewayReportAgeMs` 是当前连接最新面板上报的单调时钟年龄，未收到报告时为 null。`uartOnline` 是这条报告中的原值。超过 4 秒没有新报告时，前端显示上报超时与 UART 状态未知。仅在 `online` 和面板身份都有效时允许控制。

## 离线采样

1. 配对网关在支持历史读取时，为实时消息附加 `storeAck: true`。Server 提交 SQLite 事务后只向原连接的 `commands` 订阅返回 `{"panelStored":[gatewayBoot,panelBoot,session,tickMs,0]}`。最后一项为 1 时表示历史采样入库。回执无控制动作，拒绝外部 MQTT 注入与 retained 消息。
2. 缺失样本经 `panel/history` 传送，包含 `deviceId`、两个启动 ID、`session` 与 `sample`。仅接受当前连接、同一板对与会话、有效实时样本之前 10 分钟内的数据。按这组身份和面板 tick 去重，重复提交可再次确认。补传不改变在线状态、实时读数、看门狗告警或命令执行结果。
3. 历史页面以 `sampledAt` 显示估算采集时间，`receivedAt` 保留实际入库时间，`backfilled` 标识补传。用相邻实时采样与面板 tick 的相对位置校正时钟漂移。仅有一侧时间基准时按面板运行时间差回推。不会插值生成传感器值。旧记录沿用接收时间。分钟统计按采集时间归桶，`gapCount` 保留中断事件，`transportGap` 区分通道断开和设备报告的离线。
4. 本地 `/api/link` 与 Server 链路指标包含缓存容量 `historyCapacity`、估计待补 `historyPending`、收到补传回执 `historyReplayed`、估计丢弃 `historyDropped`。缓存位于 STM32 SRAM，约每秒一条，容量为 120 条。冷启动、UART 会话切换或超容量会限制可恢复的范围。通信事件使用独立队列。

## SQLite

`GIENAH_PANEL_STORE` 默认为 `./data/panel.sqlite`，设为空字符串使用内存数据库。使用 WAL 和事务更新命令及其关联事件，服务器重启后，历史仍可访问，重启前未完成的命令转为结果未确认。

默认保留原粒度遥测 24 小时、分钟聚合 30 天、通信日志 7 天、命令 30 天。周期清理分别按全库 50 万、50 万、10 万和 5 万条的上限裁剪历史。原粒度与分钟聚合在同一 SQLite 事务中更新，升级后接收的新数据开始形成分钟聚合。已知设备的最后一次状态单独保存。周期清理每分钟执行一次，不需要设备在线。

现有 Broker 面向可信局域网。连接和启动/会话 ID 能筛除误投、旧连接和迟到回执，MQTT 设备身份仍需要在不可信网络部署前增加认证和加密。

## 验证

```sh
cargo test --locked --offline --all-targets
```

测试通过 loopback 运行实际 MQTT Broker、HTTP 和 SQLite，校验鉴权、命令执行确认、错误来路及 retained 回执拒绝、断线锁止、超时、日志去重、面板启动 ID 复用、分钟聚合及重启持久化。物理串口执行及双机硬件另行验收。
