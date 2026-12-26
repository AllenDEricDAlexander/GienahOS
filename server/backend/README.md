# Gienah Server 双板控制与诊断

Server 继续使用已有的 HTTP 登录、首次修改默认密码、Cookie 会话和 CSRF 校验。ESP8266 单独运行时，原访问统计、LED、Wi-Fi、诊断和 OTA 接口保持可用。

配对设备通过 MQTT 提供 `panel/telemetry`、`link/metrics`、`link/events` 和 `ack`。设备 ID、网关启动 ID 和 MQTT 连接代数必须匹配。亮度命令从 HTTP 生成，先保存数据库记录，再仅发送给当前有效网关。配对网关在发布 `panelLink: true` 的在线状态后，所有控制命令只允许由鉴权后的 Server API 发出。已配对设备重连或状态缺失时保持保护。未配对网关可在发布在线状态后接收外部 MQTT 非 retained 的原有管理命令，兼容旧固件未携带 `panelLink` 字段的情况。未知类型、重复字段、未知字段和配对亮度命令不能通过外部 MQTT 控制写入。配对数据及回执不接受 retained 消息。同一网关启动期间，会话号严格递增。STM32 备份域掉电后即使启动 ID 复用，仍可凭新的会话号重新接入。旧会话的遥测或回执不能使旧身份重新在线。面板遥测超过 4 秒或会话失联时暂停控制并保留最后有效读数。等待 6 秒仍未收到对应回执，或关联连接/会话中断后，命令标记为 UNKNOWN。已确认、拒绝和结果未确认的命令均不会自动重新下发。

## HTTP 数据

在设备路径 `/api/devices/{deviceId}` 下，登录后可查询 `/panel`、`/panel/history`、`/panel/commands`、`/link` 和 `/link/events`。分钟聚合历史另由 `/panel/history/minute` 提供。

通过 POST `/panel/brightness` 提交 `{"value":60}`。HTTP 202 返回命令记录，最终执行结果单独查询。 页面可附上本次显示的身份 `{"value":60,"expectedIdentity":{"gatewayBoot":42,"panelBoot":76,"session":3}}`。Server 在创建命令前校验该身份是否仍对应当前可控制的面板会话；过期或无法确认时返回 HTTP 409，提示刷新确认，且不创建命令或发送 MQTT。若提供身份，三项均须为完整无符号 32 位整数，不能传 null、缺失或额外字段。省略该字段仍支持原调用方式。原 `/commands` 继续展示 ESP8266 管理命令。亮度查询历史、串口事件和配对命令按数据库 ID 从新到旧分页，支持 `limit` 和 `before`，每页最多 500 条。日志还支持 `source`、`direction`、`level`、`kind`、`commandId` 精确筛选。

分钟历史采用 UTC 分钟起点，并按网关启动 ID、面板启动 ID 和会话分别聚合。每条记录包含 `bucketStart`、`firstReceivedAt`、`lastReceivedAt`、`gatewayBoot`、`panelBoot`、`session`、`sampleCount`、`gapCount`、`watchdogFailures` 和每项测量的统计。相同会话连续读取同一个面板 tick 时，短历史仍保留报告，分钟聚合只计一次实际观测。离线、过期和重启产生的断采记录计入 `gapCount`，无样本时统计值为 null。

亮度、光照、双温、堆已用量、堆总量和任务数分别提供 `{count,min,max,avg}`，六轴分别为三个对应统计值的数组。单位沿用原始采样，温度为百分之一摄氏度、加速度为 mg、角速度为 mdps。无效/缺失数据不参与平均，平均值可为小数。分钟历史与短历史使用相同的 `limit` 和 `before` 规则，按 ID 倒序分页。图表可按 `bucketStart` 排序，相同分钟内的不同会话仍是独立记录。

现有 SSE `iot-update` 新增 `panel`、`link`、`link-events` 和 `panel-command` 通知。数据新旧依据真实采样时间和当前连接。通信告警包括面板不可达、低堆内存、看门狗、接收溢出、CRC 异常、日志丢失、近期 CRC 异常记录集中出现和连续命令未确认。

## SQLite

`GIENAH_PANEL_STORE` 默认为 `./data/panel.sqlite`，设为空字符串使用内存数据库。使用 WAL 和事务更新命令及其关联事件，服务器重启后，历史仍可访问，重启前未完成的命令转为结果未确认。

默认保留原粒度遥测 24 小时、分钟聚合 30 天、通信日志 7 天、命令 30 天。周期清理分别按全库 50 万、50 万、10 万和 5 万条的上限裁剪历史。原粒度与分钟聚合在同一 SQLite 事务中更新，升级后接收的新数据开始形成分钟聚合。已知设备的最后一次状态单独保存。周期清理每分钟执行一次，不需要设备在线。

现有 Broker 面向可信局域网。连接和启动/会话 ID 能筛除误投、旧连接和迟到回执，MQTT 设备身份仍需要在不可信网络部署前增加认证和加密。

## 验证

```sh
cargo test --locked --offline --all-targets
```

测试通过 loopback 运行实际 MQTT Broker、HTTP 和 SQLite，校验鉴权、命令执行确认、错误来路及 retained 回执拒绝、断线锁止、超时、日志去重、面板启动 ID 复用、分钟聚合及重启持久化。物理串口执行及双机硬件另行验收。
