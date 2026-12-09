# 脚本资产

宿主将只读随包目录和用户数据下的 `script-overrides` 交给 `ScriptRepository::new`。`list()` 合并入口文件，`read()` 优先读覆盖层，`save()` 只写覆盖层，`restore()` 删除覆盖并重新露出内置版本。传给仓库的文件名使用包内相对路径，仓库拒绝遍历、Windows 保留名、符号链接和目录联接点。配置的根目录由宿主管理，覆盖目录应为当前用户私有。

编辑已有文件时先 `read()`，用 `TextDocument::replace_text` 更新正文，或用 `set_parameter` 只替换顶部参数的表达式，再调用 `save()`。原编码继续用于写盘。单参数更新保留原始注释与每一行的行尾，整体更新沿用首行的行尾样式。支持 UTF-8、UTF-8 BOM、GB18030 和 UTF-16 LE/BE。没有 BOM 且缺少交错零字节特征的 UTF-16 无法可靠地区分，需在编辑器中补 BOM。

`bundle()` 在内存中解析主文档，按依赖顺序收集 `lib/` 下 `IMPORT` 引用的脚本，并结构化读取 `ImgLabel/*.IL`。编辑器未保存的内容可使用 `bundle_document()`。输入目录可只读，打包不创建临时资源目录。标签的模板及文字字段交给宿主求值器处理。`list_labels()` 按文件返回可见标签的解析结果，`write_label()` 将新建、更新和改名写入用户层。`delete_label()` 删除用户覆盖并为内置标签写入 `.IL.deleted` 标记。脚本打包使用相同的可见标签集合。打包将可读标签放入 `ScriptBundle::labels`，并将逐文件读取或解析的失败原因按标签名保存在 `ScriptBundle::label_errors`，供编译器核对脚本的引用。`.IL` 的可验证兼容格式是归档工具和本仓样本采用的 JSON 结构，保留未知字段和方法编号。XML 和二进制的 `.IL` 变体缺少可验证的参考实现和样本。

其他 crate 可用 `atomic_write_bytes` 和 `atomic_write_text` 写入已有目录。函数同步同目录临时文件，再替换目标。将已编码的文本交给 `atomic_write_bytes`，或由 `TextDocument::write` 处理编码与原子写入。

从工作区运行 `cargo test -p ecs_assets --all-features`。测试直接读取随包的七个标签文件，并验证中文空格路径、覆盖还原、编码往返和 Windows 联接点拦截。真实宿主的安装包目录及其文件权限仍需在发布环境确认。
