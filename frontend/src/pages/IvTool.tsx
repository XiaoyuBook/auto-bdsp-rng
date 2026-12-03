import { useEffect, useMemo, useRef, useState } from 'react';
import type { IvObservation, IvResult } from '../contract/types';
import { STATS } from '../data/game';
import { DESKTOP_CHARACTERISTICS } from '../desktop/characteristics';
import { errorText } from '../lib/frames';
import { api, useStore } from '../store';
import { NumInput } from '../ui/common';
import { I, Spinner } from '../ui/icons';
import { natureOptions, SearchSelect } from '../ui/SearchSelect';
import './iv-tool.css';

const NO_EVS = [0, 0, 0, 0, 0, 0];
const UNKNOWN = { value: '', label: '未知' };
const CHARACTERISTICS = [UNKNOWN, ...DESKTOP_CHARACTERISTICS.flat().map((label) => ({ value: label, label }))];
const HIDDEN_POWER = [UNKNOWN, ...['格斗', '飞行', '毒', '地面', '岩石', '虫', '幽灵', '钢', '火', '水', '草', '电', '超能力', '冰', '龙', '恶']
  .map((label) => ({ value: label, label }))];
const NATURES = natureOptions({ value: '', label: '未知性格' });
const MAX_OBSERVATIONS = 20;

function displayIvs(first: number, last: number, values?: number[]) {
  if (!values || values.length === last - first + 1) return first === last ? String(first) : `${first}–${last}`;
  return values.join('、');
}
type Observation = Omit<IvObservation, 'evs'> & { evs: number[]; id: number };

export function IvPage() {
  const connected = useStore((s) => s.connected);
  const [catalog, setCatalog] = useState<Array<{ id: number; name: string }>>([]);
  const [catalogError, setCatalogError] = useState('');
  const [retry, setRetry] = useState(0);
  const [species, setSpecies] = useState(493);
  const [nature, setNature] = useState('');
  const [characteristic, setCharacteristic] = useState('');
  const [hiddenPower, setHiddenPower] = useState('');
  const [observations, setObservations] = useState<Observation[]>([
    { id: 0, level: 80, stats: [386, 268, 271, 289, 270, 280], evs: [...NO_EVS] },
  ]);
  const [results, setResults] = useState<IvResult[] | null>(null);
  const [calculating, setCalculating] = useState(false);
  const [calcError, setCalcError] = useState('');
  const nextId = useRef(1);
  const revision = useRef(0);

  useEffect(() => {
    if (!connected) return;
    let active = true;
    void api().request('iv.species', {}).then((data) => {
      if (active) { setCatalog(data); setCatalogError(''); }
    }).catch((error: unknown) => { if (active) setCatalogError(errorText(error)); });
    return () => { active = false; };
  }, [connected, retry]);

  const options = useMemo(() => catalog.map(({ id, name }) => {
    const number = String(id).padStart(3, '0');
    return { value: id, label: name, hint: `#${number}`, keywords: `#${number} ${id}` };
  }), [catalog]);
  const evTotalError = observations.some(({ evs }) => evs.reduce((sum, value) => sum + value, 0) > 510);
  const edited = () => {
    revision.current += 1;
    setCalcError('');
    setResults(null);
  };
  const changeObservation = (id: number, patch: Partial<IvObservation>) => {
    edited();
    setObservations((current) => current.map((entry) => entry.id === id ? { ...entry, ...patch } : entry));
  };
  const addObservation = () => {
    edited();
    const last = observations[observations.length - 1];
    setObservations([...observations, { id: nextId.current++, level: Math.min(last.level + 1, 100), stats: [...last.stats], evs: [...last.evs] }]);
  };
  const calculate = async () => {
    const requestRevision = revision.current;
    setCalculating(true);
    setCalcError('');
    setResults(null);
    try {
      const resolved = await api().request('iv.calc', {
        species, nature: nature || null, characteristic: characteristic || undefined, hiddenPower: hiddenPower || undefined,
        observations: observations.map(({ level, stats, evs }) => ({ level, stats, evs })),
      });
      if (revision.current === requestRevision) setResults(resolved);
    } catch (error) {
      if (revision.current === requestRevision) setCalcError(`计算失败：${errorText(error)}`);
    } finally {
      setCalculating(false);
    }
  };

  return (
    <div className="page iv-tool" data-testid="iv-tool">
      <div className="page-h"><h1>个体值计算</h1></div>
      <div className="card"><div className="card-b col" style={{ gap: 12 }}>
        <div className="fields">
          <div className="field"><label>宝可梦</label><SearchSelect value={species} options={options} onChange={(value) => { edited(); setSpecies(value); }} placeholder="名称片段或图鉴号" testId="iv-species" ariaLabel="宝可梦" /></div>
          <div className="field"><label>性格</label><SearchSelect value={nature} options={NATURES} onChange={(value) => { edited(); setNature(value); }} placeholder="性格片段" testId="iv-nature" ariaLabel="性格" /></div>
          <div className="field"><label>个性</label><SearchSelect value={characteristic} options={CHARACTERISTICS} onChange={(value) => { edited(); setCharacteristic(value); }} placeholder="个性片段" testId="iv-characteristic" ariaLabel="个性" /></div>
          <div className="field"><label>觉醒力量</label><SearchSelect value={hiddenPower} options={HIDDEN_POWER} onChange={(value) => { edited(); setHiddenPower(value); }} placeholder="属性" testId="iv-hidden-power" ariaLabel="觉醒力量" /></div>
        </div>
        {catalogError && <div className="callout warn" role="alert">读取图鉴失败：{catalogError}<button className="btn sm" onClick={() => setRetry((value) => value + 1)}>重试</button></div>}
        {!catalogError && !catalog.length && <div className="row dim"><Spinner />读取图鉴…</div>}
        <div className="col" style={{ gap: 10 }}>
          {observations.map(({ id, level, stats, evs }, index) => (
            <fieldset key={id} className="iv-observation">
              <legend>观测 {index + 1}</legend>
              <div className="row wrap">
                <label className="row" style={{ width: 145 }}><span>等级</span><NumInput aria-label={`观测 ${index + 1} 等级`} value={level} min={1} max={100} onChange={(value) => changeObservation(id, { level: value })} /></label>
                <span className="sp" />
                {observations.length > 1 && <button className="btn ghost sm" onClick={() => { edited(); setObservations((current) => current.filter((entry) => entry.id !== id)); }} aria-label={`移除观测 ${index + 1}`}><I.x s={13} />移除</button>}
              </div>
              <div className="iv-stat-grid">
                {STATS.map((name, stat) => (
                  <div className="field" key={name}>
                    <b>{name}</b>
                    <label className="col"><span className="dim">能力值</span><NumInput aria-label={`观测 ${index + 1} ${name} 能力值`} value={stats[stat]} min={1} max={9999} onChange={(value) => changeObservation(id, { stats: stats.map((number, i) => i === stat ? value : number) })} /></label>
                    <label className="col"><span className="dim">努力值</span><NumInput aria-label={`观测 ${index + 1} ${name} 努力值`} value={evs[stat]} min={0} max={252} onChange={(value) => changeObservation(id, { evs: evs.map((number, i) => i === stat ? value : number) })} /></label>
                  </div>
                ))}
              </div>
            </fieldset>
          ))}
        </div>
        <div className="row wrap">
          <button className="btn" disabled={observations.length >= MAX_OBSERVATIONS} onClick={addObservation}><I.plus s={13} />添加等级观测</button>
          <button className="btn primary" data-testid="iv-calculate" disabled={calculating || evTotalError || !catalog.length} onClick={calculate}>{calculating && <Spinner />}计算</button>
          {evTotalError && <span className="warn-t" role="alert">同一观测的努力值总和不能超过 510。</span>}
        </div>
        {calcError && <div className="callout warn" role="alert">{calcError}</div>}
        {results && (
          <div className="tbl-wrap"><table className="tbl" data-testid="iv-result"><thead><tr><th>性格</th>{STATS.map((name) => <th key={name} className="c">{name}</th>)}</tr></thead>
            <tbody>
              {results.map(({ nature: resultNature, ranges, nextLevels, values }) => <tr key={resultNature}>
                <td>{resultNature}</td>{ranges.map(([first, last], index) => <td key={STATS[index]} className="c num">
                  {first === last ? <b className={first === 31 ? 'iv31' : ''}>{first}</b> : displayIvs(first, last, values?.[index])}
                  {nextLevels?.[index] != null && <div className="dim iv-next-level">鉴别 Lv.{nextLevels[index]}</div>}
                </td>)}
              </tr>)}
              {!results.length && <tr><td colSpan={7} className="dim">没有符合观测与筛选条件的个体值。</td></tr>}
            </tbody>
          </table></div>
        )}
      </div></div>
    </div>
  );
}
