/**
 * 搜图标签编辑页：在实时画面上框选目标区域与搜索范围，截取模板并保存为 script/ImgLabel/<名称>.IL。
 * 只依赖 contract 中的 labels.* 请求；坐标一律为源像素。保存前的校验见 lib/labels.ts，后端会重复校验。
 */
import { useEffect, useMemo, useRef, useState } from 'react';
import type { ImageLabel, LabelTestResult, PreviewFrame, Rect, TemplateDraft } from '../contract/types';
import { api, navigate, setUi, toast, usePreviewFrame, useStore } from '../store';
import { I, Spinner } from '../ui/icons';
import { Modal, NumInput, Seg } from '../ui/common';
import { VideoStage, type StageFocus, type StageHandle, type StageRect } from '../ui/VideoStage';
import { copyText, rectText } from '../lib/format';
import { errorText, frameError, frameIdentity } from '../lib/frames';
import { LABEL_METHODS, OCR_METHOD, contains, emptyLabel, labelDirty, labelProblems, methodInfo, nameProblem, padRange } from '../lib/labels';

type EditTarget = 'target' | 'range';
/** 列表中的新建条目 */
const NEW = '\u0000new';
const COLORS = { target: '#4fd8c4', range: '#f2a33a', match: '#7ee787' };
const hasArea = (r: Rect) => r.w > 0 && r.h > 0;
const sameRect = (a: Rect, b: Rect) => a.x === b.x && a.y === b.y && a.w === b.w && a.h === b.h;

export function LabelPage() {
  const frame = usePreviewFrame();
  const connected = useStore((s) => s.connected);
  const video = useStore((s) => s.devices.video);
  const nav = useStore((s) => s.nav);
  const videoConnected = video.status === 'connected';
  const bounds = { w: video.sourceWidth || 1920, h: video.sourceHeight || 1080 };

  const [labels, setLabels] = useState<ImageLabel[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [query, setQuery] = useState('');
  const [sel, setSel] = useState<string | null>(null);
  const [edit, setEdit] = useState<ImageLabel | null>(null);
  const [draft, setDraft] = useState<TemplateDraft | null>(null);
  const [mode, setMode] = useState<EditTarget>('target');
  const [live, setLive] = useState<{ id: EditTarget; rect: Rect } | null>(null);
  const [pad, setPad] = useState(16);
  const [threshold, setThreshold] = useState(95);
  const [result, setResult] = useState<LabelTestResult | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState('');
  const [pendingSelect, setPendingSelect] = useState<string | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const stage = useRef<StageHandle>(null);
  const [focus, setFocus] = useState<StageFocus>();
  const pin = useRef<Promise<void> | null>(null);
  const operation = useRef(false);

  const saved = sel && sel !== NEW ? labels.find((l) => l.name === sel) : undefined;
  const isNew = sel === NEW;
  const dirty = !!edit && (isNew || labelDirty(edit, saved) || !!draft);
  const ocr = edit?.method === OCR_METHOD;
  const others = labels.map((l) => l.name).filter((n) => n !== saved?.name);
  const hasTemplate = !!draft || !!saved?.templateUrl;
  const problems = edit ? labelProblems(edit, { hasTemplate, others }) : [];
  const nameError = edit && (edit.name || !isNew) ? nameProblem(edit.name, others) : null;
  // 目标区域在截取后又被改动：模板与框选位置不一致，提示重新截取（不阻止保存）
  const templateStale = !!edit && !ocr && (draft ? !sameRect(draft.rect, edit.target) : !!saved && !sameRect(saved.target, edit.target));

  const reload = async (select?: string) => {
    const list = await api().request('labels.list', {});
    setLabels(list);
    setLoaded(true);
    return list.find((l) => l.name === select);
  };
  useEffect(() => {
    if (!connected) return;
    let active = true;
    api().request('labels.list', {}).then((list) => {
      if (!active) return;
      setLabels(list);
      setLoaded(true);
      // 从脚本页跳转时可带 name 参数直接打开对应标签
      const wanted = list.find((l) => l.name === nav.params?.name) ?? (sel ? undefined : list[0]);
      if (wanted && (!dirty || wanted.name === sel)) open(wanted);
    }).catch((err: unknown) => { if (active) setError(errorText(err)); });
    return () => { active = false; };
  }, [connected, nav.seq]);

  const open = (label: ImageLabel | null) => {
    setSel(label ? label.name : NEW);
    setEdit(label ? structuredClone(label) : emptyLabel());
    setDraft(null);
    setResult(null);
    setLive(null);
    setError('');
    setMode('target');
    // 选择可能早于首个非零画布尺寸。只保留最后一次选择，新建空标签取消待聚焦的旧范围。
    setFocus(label && hasArea(label.range) ? { rect: label.range, pad: 0.8 } : undefined);
  };
  const select = (name: string) => {
    if (busy || name === sel) return;
    if (dirty) { setPendingSelect(name); return; }
    open(name === NEW ? null : labels.find((l) => l.name === name) ?? null);
  };
  const patch = (next: Partial<ImageLabel>) => setEdit((e) => (e ? { ...e, ...next } : e));

  const act = async (id: string, retry: string, run: () => Promise<void>) => {
    if (operation.current) return;
    operation.current = true;
    setBusy(id);
    setError('');
    try { await run(); }
    catch (err) { setError(frameError(err, retry)); }
    finally { operation.current = false; setBusy(null); }
  };

  const capture = (rect: Rect, origin: PreviewFrame | null) => {
    if (!origin) { setError('等待当前视频画面显示后再截取。'); return; }
    return act('capture', '请在当前画面重新截取。', async () => {
      await pin.current;
      setDraft(await api().request('labels.captureTemplate', { rect, ...frameIdentity(origin) }));
      setResult(null);
    });
  };
  const commitRect = (id: EditTarget, rect: Rect, origin: PreviewFrame) => {
    setLive(null);
    if (!edit) return;
    if (id === 'target') {
      // 首次框选目标时自动生成搜索范围；已有范围不包含目标时保留原值，由校验提示
      const range = !hasArea(edit.range) ? padRange(rect, pad, bounds) : edit.range;
      patch({ target: rect, range });
      if (edit.method !== OCR_METHOD) void capture(rect, origin);
    } else patch({ range: rect });
    setResult(null);
  };
  const test = () => {
    const origin = stage.current?.displayedFrame();
    if (!edit || !origin) { setError('等待当前视频画面显示后再测试。'); return; }
    return act('test', '请用当前画面重新测试。', async () => {
      await pin.current;
      // 尚未保存改名时，旧模板仍以已保存的文件名读取。
      const label = !ocr && !draft && saved ? { ...edit, name: saved.name } : edit;
      setResult(await api().request('labels.test', { label, templateDraftId: draft?.draftId, ...frameIdentity(origin) }));
    });
  };
  const save = () => {
    if (!edit || problems.length || !dirty) return;
    return act('save', '请重新截取模板后保存。', async () => {
      const next = await api().request('labels.save', {
        label: edit, mode: isNew ? 'create' : 'update', previousName: saved?.name, templateDraftId: ocr ? undefined : draft?.draftId,
      });
      const fresh = await reload(next.name);
      open(fresh ?? next);
      toast(`已保存 ${next.name}.IL`, 'good');
    });
  };
  const remove = () => act('delete', '请刷新后重试。', async () => {
    if (!saved) return;
    await api().request('labels.delete', { name: saved.name });
    setConfirmDelete(false);
    const list = await api().request('labels.list', {});
    setLabels(list);
    if (list[0]) open(list[0]);
    else { setSel(null); setEdit(null); }
    toast(`已删除 ${saved.name}.IL`);
  });
  const revert = () => open(saved ?? null);

  useEffect(() => {
    const k = (e: KeyboardEvent) => {
      if (e.ctrlKey && e.key.toLowerCase() === 's') { e.preventDefault(); void save(); }
    };
    document.addEventListener('keydown', k);
    return () => document.removeEventListener('keydown', k);
  });

  const shown = (id: EditTarget) => (live?.id === id ? live.rect : edit?.[id]);
  const rects: StageRect[] = [];
  if (edit) {
    const range = shown('range')!;
    const target = shown('target')!;
    // 范围与匹配框不加文字标签：目标通常贴着范围左上角，标签会互相遮挡；颜色含义见左上角图例
    if (hasArea(range) || mode === 'range') rects.push({ id: 'range', rect: range, color: COLORS.range, dashed: mode !== 'range', editable: mode === 'range' && !busy });
    if (hasArea(target) || mode === 'target') rects.push({ id: 'target', rect: target, color: COLORS.target, label: hasArea(target) ? (ocr ? '文字区域' : '目标') : undefined, dashed: mode !== 'target', editable: mode === 'target' && !busy });
    if (result?.at) rects.push({ id: 'match', rect: result.at, color: COLORS.match, thin: true });
  }

  const visible = useMemo(() => {
    const q = query.trim().toLowerCase();
    return labels.filter((l) => !q || l.name.toLowerCase().includes(q));
  }, [labels, query]);
  const method = edit ? methodInfo(edit.method) : undefined;
  const snippet = edit?.name ? `$1 = @${edit.name}\nIF $1 >= ${threshold}\n  # ${ocr ? `识别到「${edit.text ?? ''}」` : '画面中找到目标'}\nENDIF` : '';
  const scoreTone = (s: number) => (s >= threshold ? 'good' : s >= threshold - 15 ? 'warn' : 'bad');

  return (
    <div className="page wide label-page" style={{ height: '100%', display: 'flex', flexDirection: 'column', paddingBottom: 12 }}>
      <div className="page-h">
        <h1>搜图标签</h1>
        <span className="sub">框选目标并截取模板，保存为 .IL 后在脚本里用 <code className="mono">@名称</code> 读取匹配度。</span>
        <span className="sp" />
        <button className="btn sm" onClick={() => navigate('script')}><I.code s={14} />打开脚本</button>
      </div>
      {error && <div className="callout warn" role="alert" style={{ marginBottom: 8 }}>{error}</div>}
      <div className="label-workspace">
        {/* ── 画面 ── */}
        <div className="card label-stage">
          <VideoStage ref={stage} focus={focus} frame={frame} sourceWidth={video.sourceWidth} sourceHeight={video.sourceHeight}
            rects={rects} drawable={!!edit && !busy} interactive={!!edit}
            onRectStart={(origin) => {
              const pending = api().request('devices.pinFrame', frameIdentity(origin));
              pin.current = pending;
              pending.catch(() => {}); // 截取模板时再显示错误
            }}
            onRectCancel={(sourceLost) => {
              setLive(null);
              if (sourceLost) setError('原始帧已过期。请在当前画面重新框选。');
            }}
            onRectChange={(id, rect, final, origin) => {
              if (id !== 'target' && id !== 'range') return;
              if (final) commitRect(id, rect, origin);
              else setLive({ id, rect });
            }} ariaLabel="搜图标签框选画面" />
          {!frame && <div className="stage" style={{ position: 'absolute', inset: 0 }}><div className="no-video"><I.video s={24} /><span>{videoConnected ? '正在等待视频帧…' : '视频源未连接'}</span>{!videoConnected && <button className="btn sm" onClick={() => setUi({ popover: 'video' })}>连接视频源</button>}</div></div>}
          {edit && (
            <div className="label-tools" data-no-drag>
              <Seg size="sm" value={mode} onChange={(next) => { setMode(next); setLive(null); }} options={[
                { v: 'target', l: <span className="row" style={{ gap: 5 }}><i className="swatch" style={{ background: COLORS.target }} />{ocr ? '文字区域' : '目标区域'}</span>, title: ocr ? '框选要识别文字的区域' : '框选要截取为模板的图像' },
                { v: 'range', l: <span className="row" style={{ gap: 5 }}><i className="swatch dashed" style={{ borderColor: COLORS.range }} />搜索范围</span>, title: '只在这个范围内寻找目标，范围越小越快越稳' },
              ]} />
              {result?.at && <span className="row label-tools-hint" style={{ gap: 5 }}><i className="swatch" style={{ background: COLORS.match }} />匹配位置</span>}
              <span className="label-tools-hint">{live ? `${live.rect.w}×${live.rect.h}` : `在画面上拖动框选${mode === 'target' ? (ocr ? '文字区域' : '目标') : '搜索范围'}`}</span>
            </div>
          )}
          <div className="zoombar">
            <button className="btn ghost sm" onClick={() => stage.current?.fit()}><I.fit s={14} />全图</button>
            {edit && hasArea(edit.range) && <button className="btn ghost sm" onClick={() => stage.current?.zoomTo(edit.range, 0.8)}><I.target s={14} />范围</button>}
          </div>
        </div>

        {/* ── 列表 + 属性 ── */}
        <div className="card label-panel">
          <div className="card-h">
            <h3>标签</h3><span className="dim" style={{ fontSize: 12 }}>{loaded ? labels.length : ''}</span><span className="sp" />
            <button className="btn xs" disabled={!!busy} onClick={() => select(NEW)}><I.plus s={12} />新建</button>
          </div>
          <div className="label-search">
            <I.search s={13} />
            <input className="inp sm" placeholder="搜索标签名" value={query} onChange={(e) => setQuery(e.target.value)} aria-label="搜索标签" />
          </div>
          <div className="label-list" role="listbox" aria-label="标签列表">
            {isNew && (
              <div className="list-i on label-item" role="option" aria-selected>
                <span className="label-thumb empty"><I.plus s={12} /></span>
                <div className="label-item-b"><b>{edit?.name || '新标签'}</b><span className="dim">未保存</span></div>
              </div>
            )}
            {visible.map((l) => (
              <div key={l.name} role="option" aria-selected={l.name === sel} className={'list-i label-item ' + (l.name === sel ? 'on' : '')} onClick={() => select(l.name)}>
                {l.method === OCR_METHOD ? <span className="label-thumb empty">文</span>
                  : l.templateUrl ? <img className="label-thumb" src={l.templateUrl} alt="" /> : <span className="label-thumb empty">?</span>}
                <div className="label-item-b">
                  <b>{l.name}{l.name === sel && dirty && <i className="dirty-dot" title="有未保存的修改" />}</b>
                  <span className="dim">{methodInfo(l.method)?.name ?? `方法 ${l.method}`}{l.usedBy?.length ? ` · ${l.usedBy.length} 个脚本` : ''}</span>
                </div>
              </div>
            ))}
            {loaded && !labels.length && !isNew && <div className="empty-s">还没有搜图标签。<button className="btn link" onClick={() => select(NEW)}>新建一个</button></div>}
            {loaded && labels.length > 0 && !visible.length && <div className="empty-s">没有匹配「{query}」的标签</div>}
          </div>

          {edit ? (
            <>
              <div className="label-form">
                <div className="field">
                  <label htmlFor="label-name">标签名</label>
                  <input id="label-name" className={'inp' + (nameError ? ' bad' : '')} value={edit.name} placeholder="例如 宝可表" disabled={!!busy}
                    onChange={(e) => patch({ name: e.target.value })} />
                  {nameError ? <span className="warn-t hint">{nameError}</span>
                    : <span className="hint">保存为 ImgLabel/{edit.name || '名称'}.IL{saved && edit.name !== saved.name ? `，原文件 ${saved.name}.IL 将改名` : ''}</span>}
                </div>
                <div className="field">
                  <label htmlFor="label-method">搜索方法</label>
                  <select id="label-method" className="sel" value={edit.method} disabled={!!busy} onChange={(e) => { patch({ method: Number(e.target.value) }); setResult(null); }}>
                    <optgroup label="图像匹配">{LABEL_METHODS.filter((m) => m.supported && m.id !== OCR_METHOD).map((m) => <option key={m.id} value={m.id}>{m.name}（{m.id}）</option>)}</optgroup>
                    <optgroup label="文字"><option value={OCR_METHOD}>文字识别（{OCR_METHOD}）</option></optgroup>
                    <optgroup label="兼容模式不可用">{LABEL_METHODS.filter((m) => !m.supported).map((m) => <option key={m.id} value={m.id} disabled={m.id !== edit.method}>{m.name}（{m.id}）</option>)}</optgroup>
                  </select>
                  {method && <span className={'hint' + (method.supported ? '' : ' warn-t')}>{method.hint}</span>}
                </div>

                {ocr ? (
                  <div className="field">
                    <label htmlFor="label-text">期望文字</label>
                    <input id="label-text" className="inp" value={edit.text ?? ''} placeholder="例如 野生的阿尔宙斯出现了" disabled={!!busy} onChange={(e) => patch({ text: e.target.value })} />
                    <span className="hint">分数 = 与期望文字的相似度 × 识别置信度 × 100。</span>
                  </div>
                ) : (
                  <div className="field">
                    <label>模板</label>
                    <div className="label-tpl">
                      {(saved || !draft) && <TplBox title="已保存" url={saved?.templateUrl} size={saved?.templateSize} muted={!!draft} />}
                      {draft && <>{saved && <I.chevron s={13} />}<TplBox title="新截取" url={draft.url} size={draft.rect} fresh /></>}
                      <span className="sp" />
                      <button className="btn sm" disabled={!frame || !!busy || !hasArea(edit.target)} title={hasArea(edit.target) ? '从当前画面的目标区域截取模板' : '先在画面上框选目标区域'}
                        onClick={() => capture(edit.target, stage.current?.displayedFrame() ?? null)}>
                        {busy === 'capture' ? <Spinner s={12} /> : <I.crop s={13} />}{draft || saved?.templateUrl ? '重新截取' : '截取'}
                      </button>
                    </div>
                    {templateStale && <span className="warn-t hint">目标区域已改动，模板仍是旧位置的画面，建议重新截取。</span>}
                    {!draft && !saved?.templateUrl && <span className="hint">框选目标区域后会自动从该帧截取模板。</span>}
                  </div>
                )}

                <RectField label={ocr ? '文字区域' : '目标区域'} color={COLORS.target} value={edit.target} bounds={bounds} disabled={!!busy}
                  active={mode === 'target'} onFocus={() => setMode('target')} onChange={(target) => patch({ target })} />
                <RectField label="搜索范围" color={COLORS.range} dashed value={edit.range} bounds={bounds} disabled={!!busy}
                  active={mode === 'range'} onFocus={() => setMode('range')} onChange={(range) => patch({ range })}
                  extra={<span className="row" style={{ gap: 4 }}>
                    <span className="dim" style={{ fontSize: 11.5 }}>四周</span>
                    <NumInput value={pad} min={0} max={400} width={54} className="sm" onChange={setPad} aria-label="扩展像素" />
                    <button className="btn xs" disabled={!hasArea(edit.target) || !!busy} onClick={() => patch({ range: padRange(edit.target, pad, bounds) })} title="以目标区域为中心向四周扩展，生成搜索范围">按目标生成</button>
                  </span>} />
                {hasArea(edit.range) && hasArea(edit.target) && !contains(edit.range, edit.target) && <span className="warn-t hint" style={{ marginTop: -6 }}>目标区域超出了搜索范围。</span>}

                {snippet && (
                  <div className="field">
                    <label>脚本用法<span className="sp" /><button className="btn ghost xs" onClick={() => copyText(snippet).then(() => toast('已复制'))}><I.copy s={12} />复制</button></label>
                    <pre className="label-snippet mono">{snippet}</pre>
                    {saved?.usedBy?.length ? <span className="hint">已被 {saved.usedBy.join('、')} 使用</span> : null}
                  </div>
                )}
              </div>
              <div className="label-test" aria-label="测试">
                <div className="row">
                  <b className="lbl" style={{ fontSize: 12 }}>测试</b><span className="sp" />
                  <span className="row dim" style={{ gap: 4, fontSize: 11.5 }}>及格线<NumInput value={threshold} min={1} max={100} width={50} className="sm" onChange={setThreshold} aria-label="参考阈值" /></span>
                  <button className="btn sm" disabled={!frame || !!busy || !hasArea(edit.range) || (!ocr && !hasTemplate)} onClick={test}>
                    {busy === 'test' ? <Spinner s={12} /> : <I.play s={12} />}测试当前画面
                  </button>
                </div>
                {result ? (
                  <div className="label-result" role="status">
                    {result.score !== undefined
                      ? <span className={'label-score ' + scoreTone(result.score)}>{result.score.toFixed(1)}</span>
                      : <span className="label-score muted">—</span>}
                    <div className="label-result-d">
                      {result.text !== undefined && <span>识别到「{result.text || '无内容'}」</span>}
                      {result.at && <span className="mono dim">位置 {rectText(result.at)}</span>}
                      {result.reason && <span className="warn-t">{result.reason}</span>}
                      {result.elapsedMs !== undefined && <span className="dim">用时 {result.elapsedMs} ms</span>}
                    </div>
                  </div>
                ) : <span className="hint dim">用编辑中的参数在当前画面试匹配，不会保存。</span>}
              </div>

              <div className="label-foot">
                {problems.length > 0 && dirty ? <span className="warn-t label-problem" title={problems.join('\n')}><I.warn s={13} />{problems[0]}</span>
                  : dirty ? <span className="dim label-problem">有未保存的修改</span> : <span className="dim label-problem">已保存</span>}
                <span className="sp" />
                {saved && <button className="btn ghost sm icon" disabled={!!busy} onClick={() => setConfirmDelete(true)} title="删除标签" aria-label="删除标签"><I.x s={14} /></button>}
                <button className="btn sm" disabled={!dirty || !!busy} onClick={revert}>{isNew ? '取消' : '还原'}</button>
                <button className="btn sm primary" disabled={!dirty || problems.length > 0 || !!busy} onClick={save}>{busy === 'save' ? <Spinner s={12} /> : <I.save s={13} />}保存</button>
              </div>
            </>
          ) : (
            <div className="empty-s" style={{ flex: 1 }}>{loaded ? '选择左侧标签，或新建一个。' : <Spinner s={16} />}</div>
          )}
        </div>
      </div>

      {pendingSelect !== null && (
        <Modal title="放弃未保存的修改？" width={420} onClose={() => setPendingSelect(null)} footer={<>
          <button className="btn" onClick={() => setPendingSelect(null)}>继续编辑</button>
          <button className="btn danger" onClick={() => { const name = pendingSelect; setPendingSelect(null); open(name === NEW ? null : labels.find((l) => l.name === name) ?? null); }}>放弃修改</button>
        </>}>
          <p style={{ margin: 0 }}>「{edit?.name || '新标签'}」有未保存的修改，切换后这些修改会丢失。</p>
        </Modal>
      )}
      {confirmDelete && saved && (
        <Modal title={`删除 ${saved.name}.IL？`} width={440} onClose={() => setConfirmDelete(false)} footer={<>
          <button className="btn" onClick={() => setConfirmDelete(false)}>取消</button>
          <button className="btn danger" disabled={!!busy} onClick={remove}>{busy === 'delete' && <Spinner s={12} />}删除</button>
        </>}>
          {saved.usedBy?.length
            ? <div className="callout warn"><I.warn s={15} /><span>以下脚本引用了 <code>@{saved.name}</code>，删除后运行到该行会报错：{saved.usedBy.join('、')}</span></div>
            : <p style={{ margin: 0 }}>删除后无法恢复，没有脚本引用这个标签。</p>}
        </Modal>
      )}
    </div>
  );
}

function TplBox({ title, url, size, muted, fresh }: { title: string; url?: string; size?: { w: number; h: number }; muted?: boolean; fresh?: boolean }) {
  return (
    <figure className={'label-tpl-box' + (muted ? ' muted' : '') + (fresh ? ' fresh' : '')}>
      {url ? <img src={url} alt={title + '模板'} /> : <span className="dim">无</span>}
      <figcaption>{title}{size ? ` ${size.w}×${size.h}` : ''}</figcaption>
    </figure>
  );
}

/** 源像素矩形的数值编辑；输入会被限制在画面范围内。 */
function RectField({ label, color, dashed, value, bounds, onChange, disabled, active, onFocus, extra }: {
  label: string; color: string; dashed?: boolean; value: Rect; bounds: { w: number; h: number };
  onChange: (r: Rect) => void; disabled?: boolean; active?: boolean; onFocus?: () => void; extra?: React.ReactNode;
}) {
  const set = (k: keyof Rect, v: number) => {
    const next = { ...value, [k]: v };
    next.x = Math.min(next.x, bounds.w - 1);
    next.y = Math.min(next.y, bounds.h - 1);
    next.w = Math.min(next.w, bounds.w - next.x);
    next.h = Math.min(next.h, bounds.h - next.y);
    onChange(next);
  };
  return (
    <div className={'field label-rect' + (active ? ' on' : '')} onFocusCapture={onFocus}>
      <label><i className={'swatch' + (dashed ? ' dashed' : '')} style={dashed ? { borderColor: color } : { background: color }} />{label}<span className="sp" />{extra}</label>
      <div className="rect-inputs">
        {(['x', 'y', 'w', 'h'] as const).map((k) => (
          <label key={k}>{k.toUpperCase()}<NumInput className="sm" value={value[k]} min={0} max={k === 'x' || k === 'w' ? bounds.w : bounds.h} disabled={disabled} onChange={(v) => set(k, Math.round(v))} /></label>
        ))}
      </div>
    </div>
  );
}
