import { useEffect, useRef, useState } from 'react';
import type { SeedConfig, SeedConfigKind } from '../contract/types';
import {
  api, beginSeedEdit, cancelSeedEdit, clearEyeSeed, hideSeedEditor, openEyeCanvas, refreshSeedConfigs, saveSeedEdit, setEyeSeed, shallow, startSeedTest, stopSeedTest, toast, updateSeedEdit, useStore,
} from '../store';
import { I, Spinner } from './icons';
import { NumInput, Seed } from './common';
import { scoreView } from './MatchScore';
import { rectText } from '../lib/format';
import { errorText } from '../lib/frames';
import { validSeedTimeDelay } from '../lib/seedConfig';

const KIND_TEXT: Record<SeedConfigKind, string> = { normal: '普通', tid: 'TID', transition: '过场', starter: '御三家专用' };
const NAME_RE = /^[\w\-.\u4e00-\u9fa5]+\.json$/;

/** 所有选择器共用的已保存配置列表 */
export function useSeedConfigs() {
  const list = useStore((s) => s.seedConfigs);
  const connected = useStore((s) => s.connected);
  useEffect(() => {
    if (connected && !list.length) refreshSeedConfigs().catch((err: unknown) => toast(errorText(err), 'error'));
  }, [connected]);
  return list;
}

/**
 * Seed 配置选择器 + 新增/编辑。编辑卡就地展开，眼睛范围与模板通过大画布选取，
 * 结果先进入草稿；「保存配置」才提交。
 */
export function SeedConfigField({
  value, onChange, kinds, scope, fixedId, label = 'Seed 配置（眼睛识别）', testId = 'seed-config', layout = 'field',
}: {
  value: string;
  onChange?: (id: string) => void;
  kinds?: SeedConfigKind[];
  /** 区分同一页面上的多个选择器 */
  scope: string;
  /** 固定使用的配置（例如御三家），不提供切换 */
  fixedId?: string;
  label?: string;
  testId?: string;
  /** rows：放进分组列表，选择一行、摘要与操作一行 */
  layout?: 'field' | 'rows';
}) {
  const list = useSeedConfigs();
  const id = fixedId ?? value;
  const cfg = list.find((c) => c.id === id);
  const editingHere = useScopedSeedEditor(scope, id, fixedId ? undefined : onChange);
  // 本页的眼睛识别配置，监看画面的眼睛按钮按它预览已保存的 ROI。
  useEffect(() => {
    setEyeSeed(scope, id);
    return () => clearEyeSeed(scope);
  }, [scope, id]);
  const options = list.filter((c) => !kinds || kinds.includes(c.kind));
  const lockedCfg = !!cfg?.locked?.length;

  const select = fixedId ? null : (
    <select className={layout === 'rows' ? 'sel soft' : 'sel grow'} style={layout === 'rows' ? undefined : { minWidth: 160 }} value={value} disabled={editingHere} onChange={(e) => onChange?.(e.target.value)} data-testid={testId + '-select'} aria-label={label}>
      {options.map((c) => (
        <option key={c.id} value={c.id}>{c.id}{!kinds || kinds.length > 1 ? `（${KIND_TEXT[c.kind]}）` : ''}</option>
      ))}
      {!options.some((c) => c.id === value) && <option value={value}>{value}（未找到）</option>}
    </select>
  );
  const newButton = (cls: string) => (
    <button
      className={cls}
      disabled={!cfg || lockedCfg || editingHere}
      title={lockedCfg ? '御三家专用配置不能作为新配置的起点' : '以当前配置的值为起点，另存为新的配置文件'}
      onClick={() => beginSeedEdit('create', id, scope)}
      data-testid={testId + '-new'}
    >
      <I.plus s={cls.includes('xs') ? 12 : 14} />{cls.includes('xs') ? '新增' : '新增配置'}
    </button>
  );
  const editButton = (cls: string) => (
    <button className={cls} disabled={!cfg || editingHere} onClick={() => beginSeedEdit('edit', id, scope)} data-testid={testId + '-edit'}>
      <I.sliders s={cls.includes('xs') ? 12 : 14} />{cls.includes('xs') ? '编辑' : '编辑配置'}
    </button>
  );
  if (layout === 'rows') {
    return (
      <div className="seedf-rows" data-testid={testId}>
        <div className="lrow">
          <span className="lrow-k"><span className="lrow-l">{label}{fixedId && <span className="tag warn"><I.lock s={10} />固定</span>}</span></span>
          {select ?? <span className="inp soft mono seedf-fixed">{fixedId}</span>}
        </div>
        <div className="lrow">
          {cfg ? <SeedSummary c={cfg} compact /> : <span className="lrow-k dim">未找到这份配置</span>}
          {editButton('btn ghost xs')}
          {newButton('btn ghost xs')}
        </div>
        {editingHere && <div className="grp-pad"><SeedEditCard testId={testId} /></div>}
      </div>
    );
  }
  return (
    <div className="field seedf" data-testid={testId}>
      <label>
        {label}
        {fixedId && <span className="tag warn"><I.lock s={10} />固定</span>}
      </label>
      <div className="row wrap seedf-row">
        {select ?? <div className="inp grow row mono" style={{ background: 'var(--bg-1)', minWidth: 160 }}>{fixedId}</div>}
        <span className="row" style={{ gap: 6 }}>
          {newButton('btn')}
          {editButton('btn')}
        </span>
      </div>
      {cfg && !editingHere && <SeedSummary c={cfg} />}
      {editingHere && <SeedEditCard testId={testId} />}
    </div>
  );
}

/** 同步当前槽位的编辑卡与保存回执，ID 变化时调用选择回调。 */
export function useScopedSeedEditor(scope: string, id?: string, onSelect?: (id: string) => void) {
  const { edit, saved } = useStore((s) => ({ edit: s.seedEdit, saved: s.seedSaved }), shallow);
  const lastSaved = useRef(saved);
  useEffect(() => {
    // SPEC-03/15：普通和托管模式复用选择器。草稿及保存回执必须同时匹配发起编辑的槽位与原配置。
    if (saved === lastSaved.current) return;
    lastSaved.current = saved;
    if (saved?.scope === scope && saved.baseId === id && saved.id !== id) onSelect?.(saved.id);
  }, [saved, scope, id, onSelect]);
  return edit?.scope === scope && edit.baseId === id;
}

function TplThumb({ url, size, h = 26 }: { url?: string; size?: { w: number; h: number }; h?: number }) {
  if (!url) return <span className="tpl-empty" style={{ height: h }}>无模板</span>;
  return <img className="tpl-thumb" src={url} alt="眼睛模板" style={{ height: h }} title={size ? `${size.w}×${size.h}` : undefined} />;
}

/** 只读摘要：玩家无需打开编辑就能看到这份配置在用什么参数 */
function SeedSummary({ c, compact }: { c: SeedConfig; compact?: boolean }) {
  const a = c.advanced;
  const timing = `Time ${a.timeDelay} · Adv ${a.advanceDelay}/${a.advanceDelay2} · Timeline ${a.timelineNpc} · PK ${a.pokemonNpc}${c.onePkNpc ? ' · 1 PK NPC' : ''}`;
  // 紧凑摘要只留模板、ROI 和阈值，NPC 与时序参数在悬停提示和编辑卡里。
  return (
    <div className={'seed-sum' + (compact ? ' compact' : '')} data-testid="seed-summary" title={compact ? `NPC ${c.npc} · ${timing}` : undefined}>
      <TplThumb url={c.templateUrl} size={c.templateSize} />
      <span>ROI <b className="num">{c.roi.w}×{c.roi.h}</b></span>
      <span>阈值 <b className="num">{c.threshold.toFixed(2)}</b></span>
      {!compact && <span>NPC <b className="num">{c.npc}</b></span>}
      {!compact && <span className="dim">{timing}</span>}
      {c.locked?.length ? <span className="tag warn"><I.lock s={10} />{KIND_TEXT[c.kind]}</span> : null}
    </div>
  );
}

/** 在已激活的配置槽下展示草稿编辑卡，保存或取消都会关闭该槽的卡片。 */
export function SeedEditCard({ testId }: { testId: string }) {
  const e = useStore((s) => s.seedEdit)!;
  const list = useStore((s) => s.seedConfigs);
  const overlay = useStore((s) => s.overlay);
  const framing = useStore((s) => s.framing);
  const { capture, result, recent, warning } = useStore((s) => ({ capture: s.capture, result: s.captureTestResult, recent: s.lastSuccessfulSeed, warning: s.captureWarning }), shallow);
  const videoReady = useStore((s) => s.devices.video.status === 'connected');
  const [saving, setSaving] = useState(false);
  const [previewError, setPreviewError] = useState('');
  const [startingTest, setStartingTest] = useState(false);
  const [testAt, setTestAt] = useState<number | null>(null);
  const ref = useRef<HTMLDivElement>(null);
  const c = e.cfg;
  const base = list.find((x) => x.id === e.baseId);
  const lock = new Set(c.locked ?? []);
  const needsTemplate = !e.template && (c.needsTemplateCapture ?? !c.hasTemplate) && !lock.has('template');
  const previewId = e.mode === 'create' ? e.baseId : c.id;

  useEffect(() => {
    ref.current?.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
    // SPEC-15/18：TID 子页切换、过场折叠及托管切换均会卸载编辑器，不能留下仍可发送保活键的试测。
    return () => hideSeedEditor(e);
  }, [e.scope, e.baseId]);
  // 按草稿计算匹配反馈（画布打开时由画布接管）
  useEffect(() => {
    if (framing) return;
    let active = true;
    const t = setTimeout(() => {
      api().request('config.previewRoi', { configId: previewId, roi: c.roi, threshold: c.threshold, templateDraftId: e.template?.draftId })
        .then(() => { if (active) setPreviewError(''); })
        .catch((error: unknown) => { if (active) setPreviewError(errorText(error)); });
    }, 90);
    return () => { active = false; clearTimeout(t); };
  }, [c.roi, c.threshold, e.template, previewId, framing]);

  const nameErr =
    e.mode !== 'create' ? null : !c.id.trim() ? '请输入配置名' : !NAME_RE.test(c.id) ? '以 .json 结尾，只用字母、数字、中文和 - _ .' : list.some((x) => x.id === c.id) ? '已有同名配置' : null;
  const dirty = e.mode === 'create' || !!e.template || JSON.stringify({ ...c }) !== JSON.stringify(base ?? {});
  const roiChanged = base && rectText(base.roi) !== rectText(c.roi);
  const thChanged = base && base.threshold !== c.threshold;
  const sv = scoreView(overlay.matchPreview ? overlay.matchScore : undefined, c.threshold, overlay.matchReason);
  const tplUrl = e.template?.url ?? c.templateUrl;
  const tplSize = e.template ? { w: e.template.rect.w, h: e.template.rect.h } : c.templateSize;

  // SPEC-03/15: 白屏等待以秒计入校正时钟，拒绝负值和非有限值，Timeline NPC 的 -1 独立保留。
  const timeDelayError = !lock.has('advanced') && !validSeedTimeDelay(c.advanced.timeDelay);
  const save = async () => {
    if (nameErr) return toast(nameErr, 'warn');
    if (timeDelayError) return toast('时间延迟必须为非负有限秒数', 'warn');
    setSaving(true);
    try {
      const usedBy = base?.usedBy ?? [];
      const id = await saveSeedEdit();
      toast(`${e.mode === 'create' ? '已新建并选中' : '已保存'} ${id}${e.mode === 'edit' && usedBy.length > 1 ? `（影响：${usedBy.join('、')}）` : ''}`, 'good');
    } catch (err) {
      toast(String((err as Error).message ?? err), 'error');
    } finally {
      setSaving(false);
    }
  };
  const test = async () => {
    // SPEC-15: 匹配预览可读取草稿；采样必须使用磁盘上的同一份配置。
    if (dirty || saving || !base?.hasTemplate || (c.kind === 'transition' && !recent)) return;
    setTestAt(Date.now());
    setStartingTest(true);
    try {
      await startSeedTest(base);
    } catch (err) {
      toast(errorText(err), 'error');
    } finally {
      setStartingTest(false);
    }
  };
  // SPEC-18：重开编辑器时仍可能在等停止终态，不能因本地时间戳丢失而隐藏停止按钮和告警。
  const testing = capture?.test === true;
  const testResult = testAt !== null && !capture && result && result.at >= testAt ? result : null;

  const adv = c.advanced;
  const setAdv = (k: keyof typeof adv, v: number) => updateSeedEdit({ advanced: { ...adv, [k]: v } });
  const num = (label: string, v: number, on: (n: number) => void, min = -10, max = 999, hint?: string, unit?: string) => (
    <div className="field">
      <label>{label}</label>
      <NumInput value={v} min={min} max={max} onChange={on} suffix={unit} />
      {hint && <span className="hint">{hint}</span>}
    </div>
  );

  return (
    <div className="seed-edit" ref={ref} data-testid={testId + '-editor'}>
      <div className="seed-edit-h">
        <b>{e.mode === 'create' ? '新增配置' : '编辑配置'}</b>
        {e.mode === 'create' ? <span className="dim">以 {e.baseId} 的当前值为起点</span> : <span className="mono dim">{c.id}</span>}
        <span className="tag">{KIND_TEXT[c.kind]}</span>
        <span className="sp" />
        {dirty && <span className="tag link">草稿 · 未保存</span>}
      </div>

      {lock.size > 0 && (
        <div className="callout warn" data-testid="seed-locked-note">
          <I.lock s={14} />
          <span>{c.lockedReason ?? '此配置的部分参数由程序固定。'}可以调整眼睛范围 ROI 和匹配阈值{!lock.has('template') && '，也可以自行截取眼睛模板'}。</span>
        </div>
      )}

      {e.mode === 'create' && (
        <div className="field">
          <label>新配置名</label>
          <input className={'inp mono ' + (nameErr ? 'bad' : '')} value={c.id} onChange={(ev) => updateSeedEdit({ id: ev.target.value.trim() })} data-testid="seed-name" spellCheck={false} />
          <span className={'hint ' + (nameErr ? 'warn-t' : '')}>{nameErr ?? '保存为独立文件，并在当前选择器中自动选中'}</span>
        </div>
      )}

      <div className="seed-sec">
        <div className="sec-t">眼睛识别</div>
        {needsTemplate && <div className="callout warn" role="status" data-testid="seed-needs-template">
          <I.warn s={14} />首次使用此配置前，请连接视频，截取一张睁眼画面的模板并保存。
        </div>}
        <div className="eye-rows">
          <div className="eye-row">
            <div className="eye-k">眼睛范围 ROI<small className="hint-d">程序搜索眼睛的区域</small></div>
            <div className="eye-v">
              <b className="num" data-testid="seed-roi">{c.roi.w}×{c.roi.h}</b>
              <span className="dim mono" style={{ fontSize: 11.5 }}>@ {c.roi.x},{c.roi.y}</span>
              {roiChanged && <span className="tag link">已改</span>}
            </div>
            <button className={'btn' + (framing?.mode === 'roi' ? ' on' : '')} onClick={() => openEyeCanvas('roi')} data-testid="open-roi"><I.crop s={14} />框选眼睛范围</button>
          </div>
          <div className="eye-row">
            <div className="eye-k">眼睛模板<small className="hint-d">用于匹配的单只眼睛小图</small></div>
            <div className="eye-v">
              <TplThumb url={tplUrl} size={tplSize} h={32} />
              {tplSize && <span className="num dim" style={{ fontSize: 12 }}>{tplSize.w}×{tplSize.h}</span>}
              {e.template && <span className="tag link" data-testid="tpl-draft">新模板</span>}
              {lock.has('template') && <span className="tag warn"><I.lock s={10} />内置</span>}
            </div>
            {lock.has('template') ? (
              <span className="dim lock-why">内置模板，固定不变</span>
            ) : (
              <button className={'btn' + (framing?.mode === 'template' ? ' on' : '')} onClick={() => openEyeCanvas('template')} data-testid="open-template"><I.eye s={14} />截取眼睛模板</button>
            )}
          </div>
          <div className="eye-row">
            <div className="eye-k">匹配阈值<small className="hint-d">分数不低于它才算看到眼睛</small></div>
            <div className="eye-v grow">
              {/* SPEC-15: 两种控件均允许完整配置范围，闭眼检测的下界不会限制阈值编辑。 */}
            <input type="range" min={0} max={1} step={0.01} value={c.threshold} onChange={(ev) => updateSeedEdit({ threshold: +ev.target.value })} aria-label="匹配阈值滑块" style={{ flex: 1, minWidth: 80 }} />
              {thChanged && <span className="tag link">已改</span>}
            </div>
            <NumInput value={c.threshold} min={0} max={1} step={0.01} onChange={(v) => updateSeedEdit({ threshold: Math.round(v * 100) / 100 })} width={84} aria-label="匹配阈值" data-testid="seed-threshold" />
          </div>
        </div>
        {previewError && <div className="callout warn" role="alert">{previewError}</div>}
        <div className="row live-score">
          <span className="dim">按草稿实时匹配</span>
          <b className={'num ' + sv.cls} title={sv.title} data-testid="seed-score">{sv.text}</b>
          <span className="dim">/ 阈值 {c.threshold.toFixed(2)}</span>
          {sv.tone === 'none' && overlay.matchReason && <span className="dim" style={{ fontSize: 11.5 }}>{overlay.matchReason}</span>}
        </div>
      </div>

      <div className="seed-sec">
        <div className="sec-t">时序参数 {lock.has('advanced') && <span className="tag warn"><I.lock s={10} />固定</span>}</div>
        {lock.has('advanced') || lock.has('npc') ? (
          <dl className="kv lock-kv" data-testid="seed-locked-values">
            <dt>NPC 数</dt><dd className="num">{c.npc}</dd>
            <dt>时间延迟 Time Delay</dt><dd className="num">{adv.timeDelay}</dd>
            <dt>帧数延迟 Advance Delay</dt><dd className="num">{adv.advanceDelay}</dd>
            <dt>帧数延迟 Advance Delay 2</dt><dd className="num">{adv.advanceDelay2}</dd>
            <dt>Timeline NPC 数</dt><dd className="num">{adv.timelineNpc}</dd>
            <dt>宝可梦 NPC 数</dt><dd className="num">{adv.pokemonNpc}</dd>
            <dt>1 PK NPC 校正</dt><dd>{c.onePkNpc ? '开启' : '关闭'}</dd>
            <dt>锁定原因</dt><dd className="dim" style={{ fontSize: 12 }}>{c.lockedReason ?? '由程序固定'}</dd>
          </dl>
        ) : (
          <>
            <div className="fields">
              {num('NPC 数', c.npc, (v) => updateSeedEdit({ npc: v }), 0, 99)}
              <div className="field">
                <label htmlFor="seed-time-delay">时间延迟（秒）</label>
                <input id="seed-time-delay" className="inp num" type="number" min={0} step="any"
                  value={Number.isFinite(adv.timeDelay) ? adv.timeDelay : ''}
                  aria-invalid={timeDelayError} aria-describedby="seed-time-delay-hint"
                  onChange={(e) => setAdv('timeDelay', e.currentTarget.valueAsNumber)} />
                <span id="seed-time-delay-hint" className={timeDelayError ? 'warn-t' : 'hint'}>
                  {timeDelayError ? '时间延迟必须为非负有限秒数' : '可填 0 或小数秒，例如 0.25。'}
                </span>
              </div>
              {num('帧数延迟', adv.advanceDelay, (v) => setAdv('advanceDelay', v), 0, 9999, 'Advance Delay', '帧')}
              {num('帧数延迟 2', adv.advanceDelay2, (v) => setAdv('advanceDelay2', v), 0, 9999, 'Advance Delay 2', '帧')}
              {num('Timeline NPC 数', adv.timelineNpc, (v) => setAdv('timelineNpc', v), -1, 99)}
              {num('宝可梦 NPC 数', adv.pokemonNpc, (v) => setAdv('pokemonNpc', v), 0, 99)}
            </div>
            <label className="chk" style={{ whiteSpace: 'normal', alignItems: 'flex-start' }}>
              <input type="checkbox" checked={c.onePkNpc} onChange={(ev) => updateSeedEdit({ onePkNpc: ev.target.checked })} style={{ marginTop: 2 }} data-testid="seed-onepk" />
              <span>1 PK NPC 校正<span className="dim" style={{ display: 'block', fontSize: 11.5 }}>场景里有 1 只会走动的宝可梦 NPC 时，校正按 noisy 模型处理</span></span>
            </label>
          </>
        )}
      </div>

      <div className="seed-edit-f">
        {dirty && <span className="hint">请先保存后再试测</span>}
        {c.kind === 'transition' && <span className="row wrap hint">最近成功 Seed：{recent ? <><Seed v={recent.seed0} label="Seed0" /><Seed v={recent.seed1} label="Seed1" /></> : '暂无，请先测种'}</span>}
        {(testing || testAt !== null) && warning?.test && <span className="warn-t" role="status">{warning.message}</span>}
        {testing && <span className="row" style={{ gap: 6 }}><Spinner />测试捕捉：眨眼 {capture!.done}/{capture!.total}</span>}
        {testResult && <span className={'row ' + (testResult.ok ? 'good-t' : 'warn-t')} style={{ gap: 6, fontSize: 12 }} data-testid="seed-test-result">{testResult.ok ? <I.check s={13} /> : <I.warn s={13} />}{testResult.message}</span>}
        {testing
          ? <button className="btn danger" onClick={stopSeedTest}>停止测试</button>
          : <button className="btn" onClick={test} disabled={dirty || saving || startingTest || !videoReady || !!capture || !base?.hasTemplate || (c.kind === 'transition' && !recent)} title={dirty ? '请先保存后再试测' : '使用已保存的配置试测'} data-testid="seed-test">{startingTest ? <Spinner /> : <I.eye s={14} />}{testResult ? '再次测试' : '测试捕捉'}</button>}
        <span className="sp" />
        <button className="btn" disabled={saving || startingTest || testing} onClick={cancelSeedEdit} data-testid="seed-cancel">取消</button>
        <button className="btn primary" disabled={saving || startingTest || testing || !dirty || !!nameErr || timeDelayError} onClick={save} data-testid="seed-save">{saving ? <Spinner /> : <I.save s={14} />}保存配置</button>
      </div>
    </div>
  );
}
