use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
};
use tempfile::NamedTempFile;

/// 文本表的编码格式。两种格式均使用 UTF-8、CRLF 行尾及 CSV 引号转义规则。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DelimitedFormat {
    /// 逗号分隔，适合文件导出。
    Csv,
    /// 制表符分隔，适合文件或剪贴板。
    Tsv,
}

impl DelimitedFormat {
    fn writer<W: Write>(self, output: W) -> csv::Writer<W> {
        let delimiter = match self {
            Self::Csv => b',',
            Self::Tsv => b'\t',
        };
        csv::WriterBuilder::new()
            .delimiter(delimiter)
            .terminator(csv::Terminator::CRLF)
            .from_writer(output)
    }
}

/// 一次导出的阶段。取消和进入提交阶段使用同一个原子状态决出先后。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ExportStage {
    /// 选择路径或流式写临时文件，可以请求取消。
    Preparing,
    /// 已刷新并持有独立临时文件，进入目标替换阶段，取消不再受理。
    Saving,
    /// 已原子替换目标文件。
    Completed,
    /// 取消被接受，目标文件保持原状。
    Cancelled,
    /// 写入、刷新或替换失败，目标文件保持原状。
    Failed,
}

/// 可跨线程克隆的阶段观察及取消句柄。
#[derive(Clone, Debug)]
pub struct ExportControl(Arc<AtomicU8>);

impl ExportControl {
    /// 返回当前状态。`Cancelled` 表示无法再提交，工作线程仍可能正在清理临时文件。
    pub fn stage(&self) -> ExportStage {
        match self.0.load(Ordering::Acquire) {
            0 => ExportStage::Preparing,
            1 => ExportStage::Saving,
            2 => ExportStage::Completed,
            3 => ExportStage::Cancelled,
            _ => ExportStage::Failed,
        }
    }

    /// 只在 `Preparing` 受理取消。仅第一次成功变更状态的请求返回 `true`。
    pub fn cancel(&self) -> bool {
        self.transition(ExportStage::Preparing, ExportStage::Cancelled)
    }

    fn transition(&self, from: ExportStage, to: ExportStage) -> bool {
        self.0
            .compare_exchange(from as u8, to as u8, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

/// 文本转换或文件提交的失败原因。
#[derive(Debug)]
pub enum ExportError {
    /// 已受理取消，目标文件未被替换。
    Cancelled,
    /// 文本超过调用方指定的最大 UTF-8 字节数。
    ClipboardLimit,
    /// I/O、记录列数不匹配等底层错误。
    Write(csv::Error),
}

impl std::fmt::Display for ExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => f.write_str("导出已取消"),
            Self::ClipboardLimit => f.write_str("导出超过剪贴板容量"),
            Self::Write(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ExportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Write(error) => Some(error),
            _ => None,
        }
    }
}

impl From<csv::Error> for ExportError {
    fn from(error: csv::Error) -> Self {
        Self::Write(error)
    }
}

impl From<io::Error> for ExportError {
    fn from(error: io::Error) -> Self {
        Self::Write(error.into())
    }
}

/// 流式写入及刷新完成后，切换到 `Saving` 的一次性许可。
/// 上游可在表注册锁内核对数据版本，再调用 `begin` 使删除和提交排序确定。
pub struct SavePermit<'a>(&'a ExportControl);

impl SavePermit<'_> {
    /// 与取消竞争进入 `Saving`。成功后外部取消和数据源移除都无法阻止提交。
    pub fn begin(self) -> bool {
        self.0
            .transition(ExportStage::Preparing, ExportStage::Saving)
    }
}

/// 一次性文件导出任务。创建后可在选路径时共享控制句柄，之后移交给 I/O 线程。
#[derive(Debug)]
pub struct ExportJob(ExportControl);

impl Default for ExportJob {
    fn default() -> Self {
        Self(ExportControl(Arc::new(AtomicU8::new(
            ExportStage::Preparing as u8,
        ))))
    }
}

impl ExportJob {
    /// 获取共享取消及阶段句柄。任务初始处于 `Preparing`。
    pub fn control(&self) -> ExportControl {
        self.0.clone()
    }

    /// 在与目标同目录的唯一临时文件中逐行写入，完成 `flush` 和 `sync_all`。
    /// `headers` 和行元素为 UTF-8 文本，列数不一致视为失败。`rows` 是完整输出顺序的迭代器。
    /// 成功后开始 `Saving`，由返回值持有全部待提交数据。若取消先到达，不替换目标。
    pub fn prepare<H, R, S>(
        self,
        destination: impl AsRef<Path>,
        format: DelimitedFormat,
        headers: &[H],
        rows: impl IntoIterator<Item = R>,
    ) -> Result<PendingExport, ExportError>
    where
        H: AsRef<str>,
        R: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.prepare_guarded(destination, format, headers, rows, |permit| {
            permit.begin();
        })
    }

    /// 流式写入并刷新成功后调用 `approve`，由调用方在源数据的短临界区判断是否进入 `Saving`。
    /// 未使用许可或取消先到均返回 `Cancelled`。临时文件的写入、刷新和释放在回调之外执行。
    pub fn prepare_guarded<H, R, S>(
        self,
        destination: impl AsRef<Path>,
        format: DelimitedFormat,
        headers: &[H],
        rows: impl IntoIterator<Item = R>,
        approve: impl FnOnce(SavePermit<'_>),
    ) -> Result<PendingExport, ExportError>
    where
        H: AsRef<str>,
        R: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let result = self.prepare_file(destination.as_ref(), format, headers, rows);
        match result {
            Ok((temporary, destination, rows)) => {
                approve(SavePermit(&self.0));
                if self.0.stage() == ExportStage::Saving {
                    Ok(PendingExport {
                        control: self.control(),
                        temporary: Some(temporary),
                        destination,
                        rows,
                    })
                } else {
                    Err(ExportError::Cancelled)
                }
            }
            Err(error) => {
                if self
                    .0
                    .transition(ExportStage::Preparing, ExportStage::Failed)
                {
                    Err(error)
                } else {
                    Err(ExportError::Cancelled)
                }
            }
        }
    }

    fn prepare_file<H, R, S>(
        &self,
        destination: &Path,
        format: DelimitedFormat,
        headers: &[H],
        rows: impl IntoIterator<Item = R>,
    ) -> Result<(NamedTempFile, PathBuf, usize), ExportError>
    where
        H: AsRef<str>,
        R: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.check_cancelled()?;
        // 固定绝对路径，避免两阶段之间的进程工作目录变化导致跨盘或写错目标。
        let destination = std::path::absolute(destination)?;
        let parent = destination
            .parent()
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        let mut temporary = tempfile::Builder::new()
            .prefix(".export-")
            .tempfile_in(parent)?;
        let count = {
            let mut writer = format.writer(temporary.as_file_mut());
            write_header(&mut writer, headers)?;
            let mut rows = rows.into_iter();
            let mut count = 0;
            loop {
                self.check_cancelled()?;
                let Some(row) = rows.next() else { break };
                self.check_cancelled()?;
                write_row(&mut writer, row)?;
                count += 1;
            }
            writer.flush()?;
            count
        };
        self.check_cancelled()?;
        temporary.as_file().sync_all()?;
        Ok((temporary, destination, count))
    }

    fn check_cancelled(&self) -> Result<(), ExportError> {
        if self.0.stage() == ExportStage::Cancelled {
            Err(ExportError::Cancelled)
        } else {
            Ok(())
        }
    }
}

impl Drop for ExportJob {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// 已进入 `Saving` 的导出。表被删除后本对象依然能提交。
/// 丢弃未提交的对象会清理临时文件并标记失败。
#[derive(Debug)]
#[must_use = "应调用 commit 完成文件替换"]
pub struct PendingExport {
    control: ExportControl,
    temporary: Option<NamedTempFile>,
    destination: PathBuf,
    rows: usize,
}

impl PendingExport {
    /// 以原子重命名替换同目录的目标。返回绝对目标路径和输出的内容行数。
    /// 替换失败由调用方报告，原目标及已存在的目录保持原状。
    pub fn commit(mut self) -> Result<ExportResult, ExportError> {
        // TempPath 先关闭写句柄再重命名，兼容 Windows 文件分享语义。
        let temporary = self
            .temporary
            .take()
            .expect("导出仅提交一次")
            .into_temp_path();
        match temporary.persist(&self.destination) {
            Ok(()) => {
                self.control
                    .transition(ExportStage::Saving, ExportStage::Completed);
                Ok(ExportResult {
                    path: self.destination.clone(),
                    rows: self.rows,
                })
            }
            Err(error) => {
                self.control
                    .transition(ExportStage::Saving, ExportStage::Failed);
                Err(error.error.into())
            }
        }
    }
}

impl Drop for PendingExport {
    fn drop(&mut self) {
        self.control
            .transition(ExportStage::Saving, ExportStage::Failed);
    }
}

/// 一次已提交的文件导出结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportResult {
    /// 目标文件绝对路径。
    pub path: PathBuf,
    /// 内容行数，不含表头。
    pub rows: usize,
}

/// 完成编码的剪贴板文本，由宿主把文本写入系统剪贴板。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardText {
    /// 带表头的 UTF-8 文本，行尾为 CRLF。
    pub text: String,
    /// 内容行数，不含表头。
    pub rows: usize,
}

/// 编码 CSV 或 TSV 文本，`max_bytes` 是包含表头、转义和换行的最大 UTF-8 字节数。
/// 超限返回 `ClipboardLimit`，调用方可以保留原剪贴板内容。
pub fn format_clipboard<H, R, S>(
    format: DelimitedFormat,
    headers: &[H],
    rows: impl IntoIterator<Item = R>,
    max_bytes: usize,
) -> Result<ClipboardText, ExportError>
where
    H: AsRef<str>,
    R: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut output = BoundedText {
        bytes: Vec::new(),
        max_bytes,
        exceeded: false,
    };
    let result = (|| -> Result<usize, ExportError> {
        let mut writer = format.writer(&mut output);
        write_header(&mut writer, headers)?;
        let mut count = 0;
        for row in rows {
            write_row(&mut writer, row)?;
            count += 1;
        }
        writer.flush()?;
        Ok(count)
    })();
    if output.exceeded {
        return Err(ExportError::ClipboardLimit);
    }
    let rows = result?;
    let text = String::from_utf8(output.bytes).expect("仅写入 UTF-8 文本");
    Ok(ClipboardText { text, rows })
}

fn write_header<W: Write, H: AsRef<str>>(
    writer: &mut csv::Writer<W>,
    headers: &[H],
) -> csv::Result<()> {
    if headers.is_empty() {
        Ok(())
    } else {
        writer.write_record(headers.iter().map(|value| value.as_ref().as_bytes()))
    }
}

fn write_row<W, R, S>(writer: &mut csv::Writer<W>, row: R) -> csv::Result<()>
where
    W: Write,
    R: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    for cell in row {
        writer.write_field(cell.as_ref().as_bytes())?;
    }
    writer.write_record(std::iter::empty::<&[u8]>())
}

struct BoundedText {
    bytes: Vec<u8>,
    max_bytes: usize,
    exceeded: bool,
}

impl Write for BoundedText {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > self.max_bytes - self.bytes.len() {
            self.exceeded = true;
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.bytes.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
