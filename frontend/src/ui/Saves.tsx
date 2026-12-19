import { useEffect, useState } from 'react';
import type { SaveLayout, ShortcutDirection, TrainerSave, TrainerSaves } from '../contract/types';
import { errorText } from '../lib/frames';
import { activeSave, MASTER_BALL_MAX, newSave, normalizeLayout, normalizeSaves, SAVE_LIMIT, SAVE_NAME_MAX, saveError, savesError, SHORTCUT_DIRECTIONS, VERSION_LABELS } from '../lib/saves';
import { getState, refreshSaves, saveSaves, setUi, toast, useStore } from '../store';
import { HintIcon, Modal, NumInput, Seg, VersionMark } from './common';
import { I, Spinner } from './icons';

/** 读取一次存档列表并在重连后重读。读取失败由调用方通过 savesError 提示。 */
export function useSaves() {
  const saves = useStore((s) => s.saves);
  const failed = useStore((s) => !!s.savesError);
  const connected = useStore((s) => s.connected);
  useEffect(() => {
    // 失败原因已记在 savesError，页面显示重试入口，这里不重复提示。
    if (connected && !saves && !failed) refreshSaves().catch(() => undefined);
  }, [connected, saves, failed]);
  return saves;
}

export const openSaves = () => setUi({ modal: 'saves', popover: null });
const pad5 = (n: number) => String(n).padStart(5, '0');

/** 侧栏底部的存档入口，与设备状态并列，显示当前存档与版本。 */
export function SavesDock() {
  const saves = useSaves();
  const failed = useStore((s) => s.savesError);
  const open = useStore((s) => s.ui.modal === 'saves');
  const current = activeSave(saves);
  const value = current ? current.name : failed ? '读取失败' : '…';
  return (
    <button
      className={'dock-row ' + (open ? 'open ' : '') + (failed && !current ? 'warn' : 'connected')}
      onClick={openSaves}
      data-testid="saves-dock"
      aria-label={current ? `玩家存档：${current.name}，${VERSION_LABELS[current.version]}` : '玩家存档'}
      aria-haspopup="dialog"
      title={current ? `${current.name} · ${VERSION_LABELS[current.version]} · TID ${pad5(current.tid)} · SID ${pad5(current.sid)}` : failed || '玩家存档'}
    >
      <span className="dock-k"><I.user s={15} /><span className="dock-l">存档</span></span>
      <span className="dock-v">
        {current && <VersionMark v={current.version} size={18} />}
        <b className="dock-s">{value}</b>
      </span>
    </button>
  );
}

const SCRIPT_DEFAULT = 'script';
const DIRECTION_OPTIONS = [{ v: SCRIPT_DEFAULT, l: '按脚本' }, ...SHORTCUT_DIRECTIONS] as const;

/** 快捷道具方向的一行。选「按脚本」时清除该项，运行时沿用脚本里写的默认值。 */
function DirectionRow({ label, name, value, onChange, disabled }: {
  label: string; name: string; value: ShortcutDirection | undefined; onChange: (value: ShortcutDirection | undefined) => void; disabled: boolean;
}) {
  return (
    <div className="save-form-row">
      <span className="save-form-l">{label}</span>
      <Seg<string> size="sm" label={`快捷道具里${name}的方向`} value={value ?? SCRIPT_DEFAULT} disabled={disabled}
        onChange={(v) => onChange(v === SCRIPT_DEFAULT ? undefined : (v as ShortcutDirection))}
        options={DIRECTION_OPTIONS.map(({ v, l }) => ({ v, l }))} />
    </div>
  );
}

/** 单个存档的编辑表单。提交期间整张表单只读，提交结果与界面上的内容一致；ID 原样保留，小数和越界由校验提示。 */
export function SaveForm({ draft, onChange, onDone, onCancel, busy, isNew }: {
  draft: TrainerSave; onChange: (save: TrainerSave) => void; onDone: () => void; onCancel: () => void; busy: boolean; isNew: boolean;
}) {
  const problem = saveError(draft);
  const setLayout = (patch: Partial<SaveLayout>) => onChange({ ...draft, layout: normalizeLayout({ ...draft.layout, ...patch }) });
  const ball = draft.layout.masterBall;
  return (
    <div className="save-form" data-testid="save-form">
      <div className="save-form-row">
        <label htmlFor="save-name">名称</label>
        <input id="save-name" className="inp sm" value={draft.name} autoFocus maxLength={SAVE_NAME_MAX * 2} disabled={busy}
          onChange={(e) => onChange({ ...draft, name: e.target.value })}
          onKeyDown={(e) => { if (e.key === 'Enter' && !problem && !busy) onDone(); }} />
      </div>
      <div className="save-form-row">
        <span className="save-form-l">版本</span>
        <Seg size="sm" label="游戏版本" value={draft.version} disabled={busy} onChange={(version) => onChange({ ...draft, version })}
          options={(['BD', 'SP'] as const).map((v) => ({ v, l: <><VersionMark v={v} size={15} />{VERSION_LABELS[v]}</> }))} />
      </div>
      <div className="save-form-row">
        <label htmlFor="save-tid">表 ID</label>
        <NumInput id="save-tid" className="sm" width={120} value={draft.tid} min={0} max={65535} disabled={busy} onChange={(tid) => onChange({ ...draft, tid })} />
        <label htmlFor="save-sid" className="save-form-l2">里 ID</label>
        <NumInput id="save-sid" className="sm" width={120} value={draft.sid} min={0} max={65535} disabled={busy} onChange={(sid) => onChange({ ...draft, sid })} />
      </div>
      <div className="save-form-sec">
        <span>脚本设置</span>
        <HintIcon>运行脚本前，用这里的设置替换脚本里的 _钓竿方向、_单车方向、_大师球位置。选「按脚本」时沿用脚本自己写的值；脚本没有用到的项不起作用。</HintIcon>
      </div>
      <DirectionRow label="钓鱼竿" name="钓鱼竿" value={draft.layout.rod} disabled={busy} onChange={(rod) => setLayout({ rod })} />
      <DirectionRow label="自行车" name="自行车" value={draft.layout.bike} disabled={busy} onChange={(bike) => setLayout({ bike })} />
      <div className="save-form-row">
        <span className="save-form-l">大师球</span>
        <Seg<string> size="sm" label="大师球在扔球界面的位置" value={ball === undefined ? SCRIPT_DEFAULT : 'set'} disabled={busy}
          onChange={(v) => setLayout({ masterBall: v === SCRIPT_DEFAULT ? undefined : ball ?? 1 })}
          options={[{ v: SCRIPT_DEFAULT, l: '按脚本' }, { v: 'set', l: '指定' }]} />
        {ball !== undefined && (
          <span className="save-form-ball">
            第<NumInput className="sm" width={56} value={ball} min={1} max={MASTER_BALL_MAX} disabled={busy}
              aria-label="大师球是扔球界面的第几个" onChange={(masterBall) => setLayout({ masterBall })} />个
          </span>
        )}
      </div>
      <small className="hint-d save-form-note">运行脚本前，用这里的设置替换脚本里的 _钓竿方向、_单车方向、_大师球位置。选「按脚本」时沿用脚本自己写的值；脚本没有用到的项不起作用。</small>
      <div className="save-form-f">
        {problem && <span className="bad-t">{problem}</span>}
        <span className="sp" />
        <button className="btn ghost sm" onClick={onCancel} disabled={busy}>取消</button>
        <button className="btn primary sm" onClick={onDone} disabled={busy || !!problem} data-testid="save-done">{busy ? <Spinner /> : null}{isNew ? '添加' : '完成'}</button>
      </div>
    </div>
  );
}

/**
 * 管理 BDSP 玩家存档：切换、新增、编辑、删除。每次确认都整份提交给后端，
 * 后端校验通过才替换；失败时列表保持原样并显示原因。
 */
export function SavesModal() {
  const saves = useSaves();
  const loadError = useStore((s) => s.savesError);
  const [editing, setEditing] = useState<{ draft: TrainerSave; isNew: boolean } | null>(null);
  const [confirming, setConfirming] = useState<string | null>(null);
  const busy = useStore((s) => s.savesBusy);
  const [problem, setProblem] = useState('');
  const close = () => setUi({ modal: null });

  const commit = async (next: TrainerSaves) => {
    const error = savesError(next);
    if (error) { setProblem(error); return false; }
    setProblem('');
    try {
      await saveSaves(normalizeSaves(next));
      return true;
    } catch (cause) {
      setProblem(errorText(cause));
      // 编辑框已经关掉时，失败原因改用全局提示，玩家仍能知道这次修改没有生效。
      if (getState().ui.modal !== 'saves') toast(`存档未保存：${errorText(cause)}`, 'error');
      return false;
    }
  };
  const finishEdit = async (list: TrainerSaves) => {
    if (!editing) return;
    const { draft, isNew } = editing;
    const next = isNew
      ? { active: draft.id, saves: [...list.saves, draft] }
      : { ...list, saves: list.saves.map((save) => (save.id === draft.id ? draft : save)) };
    if (await commit(next)) setEditing(null);
  };
  const remove = async (list: TrainerSaves, id: string) => {
    const rest = list.saves.filter((save) => save.id !== id);
    if (await commit({ active: list.active === id ? rest[0].id : list.active, saves: rest })) setConfirming(null);
  };

  let body;
  if (!saves) {
    body = loadError
      ? <div className="callout warn" role="alert">存档读取失败：{loadError}<button className="btn sm" onClick={() => refreshSaves().catch(() => undefined)}>重试</button></div>
      : <div className="save-loading"><Spinner /></div>;
  } else {
    const rows = editing?.isNew ? [...saves.saves, editing.draft] : saves.saves;
    body = (
      <>
        <ul className="save-list" data-testid="save-list">
          {rows.map((save) => {
            const active = save.id === saves.active;
            if (editing?.draft.id === save.id) {
              return (
                <li key={save.id} className="save-row editing">
                  <SaveForm draft={editing.draft} isNew={editing.isNew} busy={busy}
                    onChange={(draft) => setEditing({ ...editing, draft })}
                    onDone={() => finishEdit(saves)} onCancel={() => { setEditing(null); setProblem(''); }} />
                </li>
              );
            }
            if (confirming === save.id) {
              return (
                <li key={save.id} className="save-row confirm" data-testid="save-confirm">
                  <span className="save-main"><b>删除「{save.name}」？</b><small>删除后无法恢复。</small></span>
                  <button className="btn ghost xs" onClick={() => setConfirming(null)} disabled={busy}>取消</button>
                  <button className="btn xs danger" onClick={() => remove(saves, save.id)} disabled={busy} data-testid="save-delete-confirm">删除</button>
                </li>
              );
            }
            return (
              <li key={save.id} className={'save-row' + (active ? ' on' : '')} data-save={save.id}>
                <button className="save-pick" aria-pressed={active} disabled={busy || !!editing}
                  onClick={() => { if (!active) commit({ ...saves, active: save.id }); }} title={active ? '当前存档' : '切换到这个存档'}>
                  <span className="save-radio" aria-hidden="true">{active && <I.check s={12} />}</span>
                  <VersionMark v={save.version} size={24} />
                  <span className="save-main">
                    <b>{save.name}</b>
                    <small className="num">{VERSION_LABELS[save.version]} · TID {pad5(save.tid)} · SID {pad5(save.sid)}</small>
                  </span>
                </button>
                <button className="btn ghost xs" disabled={busy || !!editing} onClick={() => { setProblem(''); setEditing({ draft: { ...save }, isNew: false }); }} aria-label={`编辑：${save.name}`}>编辑</button>
                <button className="btn ghost xs" disabled={busy || !!editing || saves.saves.length <= 1}
                  title={saves.saves.length <= 1 ? '至少保留 1 个存档' : undefined}
                  onClick={() => { setProblem(''); setConfirming(save.id); }} aria-label={`删除：${save.name}`}>删除</button>
              </li>
            );
          })}
        </ul>
        {problem && <p className="save-problem bad-t" role="alert">{problem}</p>}
      </>
    );
  }
  return (
    <Modal
      title={<span className="row" style={{ gap: 6 }}>玩家存档<HintIcon>晶灿钻石和明亮珍珠的独占定点不同，启动定点时按当前存档的版本检查目标。表 ID / 里 ID 只影响展示的 PID。</HintIcon></span>}
      onClose={close}
      width={480}
      footer={
        <>
          <button className="btn ghost" style={{ marginRight: 'auto' }} disabled={!saves || busy || !!editing || saves.saves.length >= SAVE_LIMIT}
            onClick={() => { if (saves) { setProblem(''); setConfirming(null); setEditing({ draft: newSave(saves), isNew: true }); } }} data-testid="save-add">
            <I.plus s={14} />新增存档
          </button>
          <button className="btn primary" onClick={close}>完成</button>
        </>
      }
    >
      <small className="hint-d save-note">晶灿钻石和明亮珍珠的独占定点不同，启动定点时按当前存档的版本检查目标。表 ID / 里 ID 只影响展示的 PID。</small>
      {body}
    </Modal>
  );
}
