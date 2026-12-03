import { useEffect, useState } from 'react';
import type { StaticPreset, TargetFilter } from '../contract/types';
import { errorText } from '../lib/frames';
import { api, toast, useStore } from '../store';
import { Modal } from '../ui/common';
import { Spinner } from '../ui/icons';

export function StaticPresets({ filter, groups, onApply }: {
  filter: TargetFilter;
  groups: TargetFilter[];
  onApply: (filter: TargetFilter, groups: TargetFilter[]) => void;
}) {
  const connected = useStore((state) => state.connected);
  const [presets, setPresets] = useState<StaticPreset[]>([]);
  const [selection, setSelection] = useState('');
  const [name, setName] = useState<string | null>(null);
  const [error, setError] = useState('');
  const [pending, setPending] = useState(false);
  const selected = presets.find((preset) => preset.name === selection);
  const overwrite = presets.some((preset) => preset.name === name?.trim());

  useEffect(() => {
    if (!connected) return;
    let active = true;
    void api().request('static.presets', {}).then((data) => {
      if (active) { setPresets(data); setError(''); }
    }).catch((err: unknown) => { if (active) setError(errorText(err)); });
    return () => { active = false; };
  }, [connected]);

  const save = async () => {
    const trimmed = name?.trim();
    if (!trimmed || pending || (overwrite && !confirm(`覆盖筛选方案「${trimmed}」？`))) return;
    setPending(true);
    setError('');
    try {
      setPresets(await api().request('static.savePreset', { name: trimmed, filter, groups }));
      setSelection(trimmed);
      setName(null);
      toast(`已保存筛选方案「${trimmed}」`, 'good');
    } catch (err) {
      setError(errorText(err));
    } finally {
      setPending(false);
    }
  };
  const remove = async () => {
    if (!selected || pending || !confirm(`删除筛选方案「${selected.name}」？`)) return;
    setPending(true);
    setError('');
    try {
      setPresets(await api().request('static.deletePreset', { name: selected.name }));
      setSelection('');
    } catch (err) {
      setError(errorText(err));
    } finally {
      setPending(false);
    }
  };

  return (
    <>
      <div className="row wrap">
        <select className="sel" aria-label="筛选方案" value={selection} disabled={pending} onChange={(event) => setSelection(event.target.value)}>
          <option value="">已保存筛选方案</option>
          {presets.map((preset) => <option key={preset.name} value={preset.name}>{preset.name}</option>)}
        </select>
        <button className="btn sm" disabled={!selected || pending} onClick={() => selected && onApply(selected.filter, selected.groups ?? [])}>载入方案</button>
        <button className="btn sm" disabled={!connected || pending} onClick={() => { setError(''); setName(''); }}>保存筛选方案</button>
        <button className="btn sm" disabled={!selected || pending} onClick={() => void remove()}>删除方案</button>
      </div>
      {error && name === null && <div className="callout warn" role="alert">{error}</div>}
      {name !== null && <Modal title="保存筛选方案" onClose={() => { if (!pending) setName(null); }}
        footer={<button className="btn primary" disabled={!name.trim() || pending} onClick={() => void save()}>
          {pending && <Spinner s={12} />}{overwrite ? '覆盖方案' : '保存方案'}
        </button>}>
        <label className="field"><span>方案名称</span>
          <input className="inp" autoFocus maxLength={80} value={name} onChange={(event) => setName(event.target.value)}
            onKeyDown={(event) => { if (event.key === 'Enter' && !event.nativeEvent.isComposing) void save(); }} />
        </label>
        {error && <div className="callout warn" role="alert">{error}</div>}
      </Modal>}
    </>
  );
}
