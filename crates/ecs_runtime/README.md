# EasyCon 脚本运行时

`compile_bundle(&bundle)` 编译入口及导入库，`compile_text(文件名, 正文)` 编译独立脚本。编译错误带包内文件名和物理行号。`ScriptProgram::label_references()` 提供入口及导入库的静态标签引用。编译时若引用了打包阶段确认损坏的标签，直接报告标签名称、读取失败原因及脚本中的引用位置。其余标签仍由手动运行的解释器执行到表达式时求值。

入口和导入库分别维护单 `$` 变量，多个导入库共享一套库变量。函数访问定义方的变量，形参和循环计数器优先。只在另一侧声明的单 `$` 不能跨侧读取。自动任务的 `with_local_initializer` 只覆盖入口初值。`_` 和 `$$` 保留主线的只读参数及全局变量规则。

将编译后的程序、单调时钟和当前输入租约对应的适配器传给 `ScriptRuntime::new`。宿主用 `poll(budget)` 分片驱动脚本。`Runnable` 表示应尽快再次驱动，`Waiting(ms)` 表示等待剩余毫秒。等待期间宿主可响应控制消息并定时读取 `state()`。`Paused` 等待继续或停止，`Finished` 对应已经清理过的终态。

`pause()` 在当前调度边界冻结位置、等待时间、变量、调用与循环状态。已开始写入时，先通过 `GamepadSink::neutral_for_pause()` 归中并保留原租约。暂停状态下可调用 `live_edit()` 安装新程序。已执行或正在执行的语句及导入顺序须保持兼容，允许移动原文行号。`resume()` 按顺序恢复按住键和摇杆，走完冻结的等待，再执行后缀。停止、错误或运行被丢弃时，运行时清理输入并调用 `GamepadSink::release_after_run()`，宿主实现该方法时应使用同一代租约。

`integer_initializer` 只检查入口初值和其依赖。已知整数下标按拼接后的位置查找，切片左闭右开，`LEN` 按字符或元素计数。重复自拼接共享原数组，设备和自定义函数的运行时结果不在预检阶段求值。

`with_before_first_input` 注册首个物理输入前的复核，拒绝时适配器应归还未使用的租约并保持串口零报文。`with_parameter_overrides` 接受本次执行的只读 `_` 参数，其类型与脚本声明一致。`with_output` 供宿主挂接带原始文件及行号的日志、告警和蜂鸣。图像标签返回有符号整数评分，文字方法使用 0–100 百分制。`EXTERN FUNC` 通过 `with_external` 交给宿主的已注册绑定，`FROM` 字符串用于选择绑定。缺帧由 `LabelEvaluator` 返回错误，运行时报告实际表达式所在行，再清理输入。`ScriptRecorder` 接收手动输入边沿和单调毫秒值，输出可立即追加到编辑器中的录制行。

从工作区运行 `cargo test -p ecs_assets -p ecs_runtime --all-features` 和 `cargo clippy -p ecs_assets -p ecs_runtime --all-features -- -D warnings`。测试运行二十三份随包脚本，并核对五个归档玩家入口的输入动作与等待时序。虚拟时钟回归覆盖暂停热改、视觉分支和首键复核。实体手柄租约与采集帧由宿主联调验收。
