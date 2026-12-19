# EasyCon 脚本运行时

`compile_bundle(&bundle)` 编译入口及导入库，`compile_text(文件名, 正文)` 编译独立脚本。编译错误带包内文件名和物理行号。`ScriptProgram::label_references()` 提供入口及导入库的静态标签引用。编译时若引用了打包阶段确认损坏的标签，直接报告标签名称、读取失败原因及脚本中的引用位置。其余标签仍由手动运行的解释器执行到表达式时求值。

入口和导入库分别维护单 `$` 变量，多个导入库共享一套库变量。函数访问定义方的变量，形参和循环计数器优先。只在另一侧声明的单 `$` 不能跨侧读取。通用 `with_local_initializer` 只覆盖入口初值。`_` 和 `$$` 保留主线的只读参数及全局变量规则。

将编译后的程序、单调时钟和当前输入租约对应的适配器传给 `ScriptRuntime::new`。宿主用 `poll(budget)` 分片驱动脚本。`Runnable` 表示应尽快再次驱动，`Waiting(ms)` 表示等待剩余毫秒。等待期间宿主可响应控制消息并定时读取 `state()`。`Paused` 等待继续或停止，`Finished` 对应已经清理过的终态。

`pause()` 在当前调度边界冻结位置、等待时间、变量、调用与循环状态。已开始写入时，先通过 `GamepadSink::neutral_for_pause()` 归中并保留原租约。暂停状态下可调用 `live_edit()` 安装新程序。已执行或正在执行的语句及导入顺序须保持兼容，允许移动原文行号。`resume()` 按顺序恢复按住键和摇杆，走完冻结的等待，再执行后缀。停止、错误或运行被丢弃时，运行时清理输入并调用 `GamepadSink::release_after_run()`，宿主实现该方法时应使用同一代租约。

`ScriptProgram::assignments(name)` 按编译顺序枚举入口与导入库中完整匹配的赋值，保留运算符、右值原文、文件、物理行号、入口归属和最外层标记。`ScriptAssignment::fixed_integer()` 只接受直接 `=` 赋值的有符号十进制 `i32`。宿主按 [SPEC-05/09/31](../../docs/BEHAVIOR_SPEC.md) 决定哪些参数必需、能否重复以及是否注入。`replace_entry_integer` 在执行副本内按原位置整条替换入口同名直接赋值的右值，覆盖分支和函数，保留跳转、导入库和源码位置。`ScriptRuntime::assigned_in_entry(name)` 在正常执行完成后按访问过的语句地址复核入口主流程的实际赋值。

自动脚本的通用类型检查独立检查循环、动作、普通变量、函数调用与数组实际访问项。潜在注入的入口整数按动态值处理。普通参数覆盖先计算原右值并核对类型。

`with_before_first_input` 注册首个物理输入前的复核，拒绝时适配器应归还未使用的租约并保持串口零报文。`with_parameter_overrides` 接受本次执行的只读 `_` 参数，其类型与脚本声明一致。`with_output` 供宿主挂接带原始文件及行号的日志、告警和蜂鸣。图像标签返回有符号整数评分，文字方法使用 0–100 百分制。`EXTERN FUNC` 通过 `with_external` 交给宿主的已注册绑定，`FROM` 字符串用于选择绑定。缺帧由 `LabelEvaluator` 返回错误，运行时报告实际表达式所在行，再清理输入。`ScriptRecorder` 接收手动输入边沿和单调毫秒值，输出可立即追加到编辑器中的录制行。

新版伊机控脚本（火红叶绿 2.0 包）另用到五种写法，运行时一并支持：`$数组[下标] = 值` 及多级下标和复合赋值（元素类型须一致，整数可写入小数元素）；`IN` 判断子串或同类型数组成员；`PRINT` 中引号未闭合的片段按原文输出；函数外的 `RETURN` 结束脚本；`OCR(x, y, 宽, 高, "语言")` 交给 `ScriptExternal`，模块名固定为 `@builtin`，必须返回字符串。

从工作区运行 `cargo test -p ecs_assets -p ecs_runtime --all-features` 和 `cargo clippy -p ecs_assets -p ecs_runtime --all-features -- -D warnings`。测试运行二十三份随包脚本，并核对五个归档玩家入口的输入动作与等待时序。虚拟时钟回归覆盖暂停热改、视觉分支和首键复核。实体手柄租约与采集帧由宿主联调验收。
