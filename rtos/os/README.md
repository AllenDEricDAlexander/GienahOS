# GienahOS RTOS 使用指南

STM32 和原生 LX106 固件运行 [GienahOS 调度器](../kernel/src/scheduler.rs)。系统每秒 1000 个节拍，数值大的优先级先运行，0 留给 Idle。同级就绪任务按时间片轮转。执行 `sys` 可查看当前配置的节拍频率、时间片、任务槽和定时器容量。

带板载 Wi-Fi 的 ESP8266 网关由 SDK 调度。它在回调中推进 OS 时钟、串口、HTTP 和 MQTT，不能用阻塞式任务接口等待事件。该模式下，可用的 Shell 会将调度器和看门狗标记为 SDK 所有。双板版的 ESP8266 将 UART0 留给业务协议，使用 STM32 的 USART1 Shell 检查面板任务。

## 选择任务间通信方式

| 需求 | 接口 | 行为 |
| --- | --- | --- |
| 通知一个已知任务有工作 | [`notification`](../kernel/src/scheduler/notification.rs) | 每个任务有 32 个通知位。同一位多次置位会合并，读取只清除掩码命中的位 |
| 逐条传数据 | [`Queue<T, N>`](../kernel/src/sync/queue.rs) | 有界 FIFO，满时可选择返回原值或等待空间 |
| 统计资源或事件次数 | [`CountingSemaphore`](../kernel/src/sync/semaphore.rs) | 每次成功获取扣减一个令牌，达到上限时拒绝继续增加 |
| 多个任务等待同一组条件 | [`EventGroup`](core/src/event_group.rs) | 支持任一位或全部位满足。在清除位之前，匹配的等待者共享同一快照 |
| 串行访问共享对象 | [`Mutex<T>`](../kernel/src/sync/mutex.rs) | 由任务持有，支持优先级继承。中断中用通知或队列转交给任务处理 |

中断用 `notify_from_isr`、`send_from_isr` 或 `give_from_isr`。内核会请求必要的任务切换。挂起调度器时，中断仍可置位或唤醒任务，实际切换会推迟到最外层恢复调度。不要在中断、关中断区或暂停调度期间阻塞。

[面板串口任务](../../embedded/boards/stm32/f103-core/src/bsp/panel/link.rs) 展示了“环形缓冲区保存字节，通知位唤醒解析任务”的用法。中断持有接收任务的 `TaskId`，先将数据放入缓冲区，遇到帧结束符再置位。下面两个函数分别在中断和接收任务中调用。

```rust
use gienah_os_core::prelude::*;

const RX_READY: u32 = 1;

fn frame_ready(reader: TaskId) -> Result<bool, KernelError> {
    notification::notify_from_isr(reader, RX_READY)
}

fn wait_for_frame() -> Result<bool, KernelError> {
    match notification::wait(RX_READY, Timeout::from_ms(20)) {
        Ok(_) => Ok(true),
        Err(KernelError::Timeout) => Ok(false),
        Err(error) => Err(error),
    }
}
```

返回 `true` 时应处理缓冲区中已积累的数据，返回 `false` 时可做链路维护。不要按唤醒次数计算帧数。任务退出后，其句柄失效。重建接收任务时要更新中断保存的句柄，即使复用了原来的槽位。

`Timeout::Immediate` 在条件不满足时返回 `WouldBlock`，`Timeout::Ticks(n)` 限定总等待时间，`Timeout::Never` 可以持续等待。内核已经判定超时的等待不会因稍后到来的消息而成功。队列与信号量在资源可用时通知等待者，由就绪队列按优先级调度，未取得资源的任务按原剩余时间继续等待。这样首个候选任务被挂起时，其他等待者仍能继续。

## 周期任务与软件定时器

- 静态服务实现 [`PeriodicTask`](core/src/periodic.rs)，用 `start` 传入独占的静态任务栈。已有任务可以在任务入口创建 `PeriodicSchedule`，每轮调用 `run_step`。同一个计划仅能由创建它的任务推进。周期范围是 1 到 `i32::MAX` 个节拍。
- 第一次立即执行，后续保持原始相位。以 10 ms 周期为例，原计划在 100 ms 执行，实际在 103 ms 开始、121 ms 完成，下一次安排在 130 ms。统计的启动延迟为 3 ms，耗时为 18 ms，跳过 110 和 120 ms 两次。完成时恰好到达下一周期也会跳过该次。
- [软件定时器](core/src/timer.rs) 适合短小、无阻塞的回调。回调在原生时钟中断或 SDK 推进时钟的上下文中运行。多次逾期只派发一次，保留原始相位。用 `timer::delete` 回收停止或已触发的单次定时器。回调仍在执行时，删除返回 `WouldBlock`，其参数必须保持有效直至删除成功。
- 原生 LX106 按 CCOUNT 计算经过的完整节拍。延迟中断只扫描一次等待任务，并向时钟钩子报告一次最新时刻。两次处理之间不能跨过完整的 32 位 CCOUNT 周期。Cortex-M3 继续使用 SysTick，需要控制关中断时长。

## 从 Shell 定位问题

| 命令 | 重点观察 |
| --- | --- |
| `ps`、`free` | 先看任务状态、基础和有效优先级、栈水位和最大空闲块。水位检查每次最多扫描 64 字节后释放临界区。任务退出后由 Idle 或下一次创建任务时回收动态栈 |
| `sys periodic` | `runs` 为已完成次数。观察 `skipped` 是否持续增长。`max_start_delay_ticks` 反映启动推迟，`max_elapsed_ticks` 包含执行期间的抢占和阻塞时间 |
| `sys timers` | `registered` 包括已停止的句柄，`active` 为尚在计时的数量。`dispatching` 为正在执行的回调数。`missed` 统计合并掉的额外周期，`max_late_ticks` 记录最大派发延迟 |
| `sys watchdog` | 比较每个客户端的 `age_ticks` 和 `budget_ticks`。达到预算即超时，首次超时会保留到复位，迟到的心跳或注销不会清除故障 |

硬件看门狗由 Idle 统一喂养，前提是系统时钟前进且所有已注册的心跳均有效。使用 [`subscribe_named`](core/src/watchdog.rs) 时，任务应持有返回的句柄，在实际工作取得进展后调用 `pulse`。正常释放句柄会注销客户端。故障记录只保存在 RAM，复位后需要结合板级复位原因排查。

## 用 QEMU 复核

在项目根目录运行 `make test-profile PROFILE=core BOARD=stm32-bluepill` 或 `make test-profile PROFILE=core BOARD=esp8266-nodemcu` 可以检查指令执行、中断唤醒、等待超时和任务回收。通用仿真 Shell 的 `rt-test late-worker` 还会把忙循环任务的启动推迟 30 个节拍，检查高优先级任务能否在它真正运行后抢占 CPU。失败时 `stage` 会标出当前检查步骤。

执行 `make test-profile PROFILE=panel` 可在仿真面板上检查周期统计和心跳。面板保留业务任务和 `sys` 诊断命令，额外创建两个任务的抢占自测放在通用 Shell 中。以上命令只启动 QEMU。
