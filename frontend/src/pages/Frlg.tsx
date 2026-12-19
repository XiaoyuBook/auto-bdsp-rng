import { useEffect, useMemo, useRef, useState } from 'react';
import type { FrlgEntry, FrlgOptions, FrlgPackageInfo, FrlgPlan, FrlgPlanRequest, FrlgRunOptions, FrlgSettings } from '../contract/types';
import { errorText } from '../lib/frames';
import { api, toast, useStore } from '../store';
import { NumInput, rowKey, Seg } from '../ui/common';
import { I, Spinner } from '../ui/icons';
import { SearchSelect } from '../ui/SearchSelect';
import './frlg.css';

/** 火红·叶绿一键乱数：选目标、搜方案，再用用户安装的原版 2.0 脚本包生成工程并运行。 */

const STATS = ['HP', '攻击', '防御', '特攻', '特防', '速度'];
const GAME_LABEL: Record<string, string> = {
  fr_nx: '火红 · 英文 · Switch',
  fr_nx2: '火红 · 英文 · Switch 2',
  lg_nx: '叶绿 · 英文 · Switch',
  lg_nx2: '叶绿 · 英文 · Switch 2',
  fr_jpn_nx: '火红 · 日文 · Switch',
  fr_jpn_nx2: '火红 · 日文 · Switch 2',
  lg_jpn_nx: '叶绿 · 日文 · Switch',
  lg_jpn_nx2: '叶绿 · 日文 · Switch 2',
};
const STATIC_LABEL: Record<string, string> = {
  Starter: '御三家', Fossil: '化石', Gift: '赠送', GameCorner: '游戏城', Stationary: '定点', Legend: '传说', Event: '配信', Roaming: '游走',
};
const WILD_LABEL: Record<string, string> = {
  Grass: '草丛', Surfing: '冲浪', OldRod: '破旧钓竿', GoodRod: '好钓竿', SuperRod: '厉害钓竿', RockSmash: '碎岩',
};
const SHINY_LABEL: Record<string, string> = { Any: '不限', Star: '星闪', Square: '方闪', 'Star/Square': '星闪或方闪' };
const ANY = { value: 'Any', label: '不限' };

const DEFAULT_REQUEST: FrlgPlanRequest = {
  game: 'fr_nx', tid: 0, sid: 0, method: 'Static 1', category: 'Legend', location: '', pokemon: 'Mewtwo',
  maxAdvances: 100000, minAdvances: 0, ivMin: [0, 0, 0, 0, 0, 0], ivMax: [31, 31, 31, 31, 31, 31],
  shiny: 'Star/Square', nature: 'Any', gender: 'Any', ability: 'Any', hiddenType: 'Any', seedMode: null,
  directMode: false, directSeed: null, directAdvances: null,
};
const DEFAULT_OPTIONS: FrlgRunOptions = {
  paralysis: false, falseSwipe: false, continueCaptureAfterShiny: false, homeBufferAdaptiveThreshold: false,
  seedStartupScheme: 0, seedCalibrationScheme: 0, itemRngMode: false, partyEmptySlots: 1, debugLogOutput: 1,
  frameParityScheme: 1, recordShinyVideo: false, stopOnNonTargetShiny: true, updatePrecalibration: false,
};

const isWild = (method: string) => method.includes('Wild');
const version = (game: string): 'fr' | 'lg' => (game.startsWith('lg') ? 'lg' : 'fr');
const japanese = (game: string) => game.includes('_jpn_');

/** 运行用的请求：沿用方案选中的 Seed、帧数和模式，后端直接生成工程，不再重新搜索。 */
export function runRequest(request: FrlgPlanRequest, plan: FrlgPlan): FrlgPlanRequest {
  return {
    ...request,
    directMode: true,
    directSeed: plan.initial_seed.seed,
    directAdvances: plan.initial_seed.advances,
    seedMode: plan.seedMode,
  };
}

function Switch({ label, hint, checked, onChange, testId }: { label: string; hint?: string; checked: boolean; onChange: (v: boolean) => void; testId?: string }) {
  return (
    <label className="lrow" data-testid={testId}>
      {rowKey(label, hint)}
      <input className="switch" type="checkbox" checked={checked} onChange={(e) => onChange(e.target.checked)} />
    </label>
  );
}

export function FrlgPage() {
  const connected = useStore((s) => s.connected);
  const script = useStore((s) => s.script);
  const devices = useStore((s) => s.devices);
  const [options, setOptions] = useState<FrlgOptions | null>(null);
  const [loadError, setLoadError] = useState('');
  const [request, setRequest] = useState<FrlgPlanRequest>(DEFAULT_REQUEST);
  const [runOptions, setRunOptions] = useState<FrlgRunOptions>(DEFAULT_OPTIONS);
  const [entry, setEntry] = useState<FrlgEntry>('formal');
  const [supervision, setSupervision] = useState(false);
  const [packageDir, setPackageDir] = useState('');
  const [pkg, setPkg] = useState<FrlgPackageInfo | null>(null);
  const [plan, setPlan] = useState<FrlgPlan | null>(null);
  const [planning, setPlanning] = useState(false);
  const [planError, setPlanError] = useState('');
  const [starting, setStarting] = useState(false);
  const [runError, setRunError] = useState('');
  const [project, setProject] = useState('');
  const revision = useRef(0);

  useEffect(() => {
    if (!connected) return;
    let active = true;
    Promise.all([api().request('frlg.options', {}), api().request('frlg.settings', {})]).then(([loaded, settings]) => {
      if (!active) return;
      setOptions(loaded);
      setLoadError('');
      if (settings.request) setRequest({ ...DEFAULT_REQUEST, ...settings.request });
      if (settings.options) setRunOptions({ ...DEFAULT_OPTIONS, ...settings.options });
      if (settings.entry) setEntry(settings.entry);
      if (settings.supervision !== undefined) setSupervision(settings.supervision);
      if (settings.packageDir) {
        setPackageDir(settings.packageDir);
        void checkPackage(settings.packageDir, () => active);
      }
    }).catch((error: unknown) => { if (active) setLoadError(errorText(error)); });
    return () => { active = false; };
  }, [connected]);

  const settings = (): FrlgSettings => ({ packageDir, request, options: runOptions, entry, supervision });
  const save = () => { void api().request('frlg.saveSettings', { settings: settings() }).catch(() => {}); };

  async function checkPackage(dir: string, alive: () => boolean = () => true) {
    if (!dir.trim()) { setPkg(null); return; }
    try {
      const info = await api().request('frlg.package', { packageDir: dir.trim() });
      if (alive()) setPkg(info);
    } catch (error) {
      if (alive()) setPkg({ dir, formal: false, timeline: false, libraries: 0, labels: 0, problem: errorText(error) });
    }
  }

  const edit = (patch: Partial<FrlgPlanRequest>) => {
    revision.current += 1;
    setPlan(null);
    setPlanError('');
    setRequest((current) => ({ ...current, ...patch }));
  };
  const ver = version(request.game);
  const wild = isWild(request.method);
  const zhSpecies = (name: string) => options?.speciesZh[name] ?? name;
  const zhLocation = (name: string) => options?.locationZh[name] ?? name;

  const wildRows = useMemo(() => options?.wild[ver] ?? [], [options, ver]);
  const locationOptions = useMemo(() => {
    const seen = new Set<string>();
    return wildRows.filter((row) => !seen.has(row.location) && seen.add(row.location))
      .map((row) => ({ value: row.location, label: zhLocation(row.location), hint: row.location, keywords: row.location }));
  }, [wildRows, options]);
  const categoryRows = wildRows.filter((row) => row.location === request.location);
  const wildSpecies = categoryRows.find((row) => row.category === request.category)?.species ?? [];
  const staticCategories = Object.keys(options?.statics[ver] ?? {}).filter((category) => (options?.statics[ver][category] ?? []).length > 0);
  const staticTargets = options?.statics[ver][request.category] ?? [];
  const pokemonOptions = (wild ? wildSpecies.map((id) => options?.species[id] ?? String(id)) : staticTargets)
    .map((name) => ({ value: name, label: zhSpecies(name), hint: name, keywords: name }));
  const natureOptions = [ANY, ...(options?.natures ?? []).map((name) => ({ value: name, label: name }))];

  const setKind = (kind: 'static' | 'wild') => {
    if (kind === 'wild') {
      const row = wildRows[0];
      edit({ method: 'All Wild Methods', location: row?.location ?? '', category: row?.category ?? 'Grass', pokemon: row ? options?.species[row.species[0]] ?? '' : '' });
    } else {
      const category = 'Legend';
      edit({ method: 'Static 1', location: '', category, pokemon: options?.statics[ver][category]?.[0] ?? '' });
    }
  };
  const setGame = (game: string) => {
    const next = version(game);
    if (next === ver) return edit({ game });
    // 换版本后目标与地点可能不存在，回到该版本的第一个可选项。
    if (wild) {
      const row = options?.wild[next][0];
      edit({ game, location: row?.location ?? '', category: row?.category ?? 'Grass', pokemon: row ? options?.species[row.species[0]] ?? '' : '' });
    } else {
      edit({ game, pokemon: options?.statics[next][request.category]?.[0] ?? '' });
    }
  };
  const setLocation = (location: string) => {
    const row = wildRows.find((item) => item.location === location);
    edit({ location, category: row?.category ?? '', pokemon: row ? options?.species[row.species[0]] ?? '' : '' });
  };
  const setCategory = (category: string) => {
    if (wild) {
      const row = categoryRows.find((item) => item.category === category);
      edit({ category, pokemon: row ? options?.species[row.species[0]] ?? '' : '' });
    } else {
      edit({ category, pokemon: options?.statics[ver][category]?.[0] ?? '' });
    }
  };

  const search = async () => {
    const at = revision.current;
    setPlanning(true);
    setPlanError('');
    setPlan(null);
    save();
    try {
      const result = await api().request('frlg.plan', { request });
      if (revision.current === at) setPlan(result);
    } catch (error) {
      if (revision.current === at) setPlanError(errorText(error));
    } finally {
      setPlanning(false);
    }
  };
  const cancel = () => { void api().request('frlg.cancelPlan', {}).catch(() => {}); };

  const running = script.status !== 'idle' && script.status !== 'error';
  const devicesReady = devices.easycon.status === 'connected' && devices.video.status === 'connected';
  const blocker = !plan ? '先搜索方案'
    : !plan.route_support.can_start ? plan.route_support.summary
      : !pkg || pkg.problem ? (pkg?.problem ?? '先填写并检查脚本包目录')
        : entry === 'formal' && !pkg.formal ? '脚本包缺少正式版入口'
          : entry === 'timeline' && !pkg.timeline ? '脚本包缺少时间轴版入口'
            : !devicesReady ? '先连接视频源和伊机控'
              : running ? '已有脚本在运行' : '';
  const start = async () => {
    if (!plan || blocker) return;
    setStarting(true);
    setRunError('');
    save();
    try {
      const result = await api().request('frlg.run', {
        packageDir: packageDir.trim(), entry, request: runRequest(request, plan), options: runOptions, supervision,
      });
      setProject(result.project);
      toast('已生成工程并开始运行', 'good');
    } catch (error) {
      setRunError(errorText(error));
    } finally {
      setStarting(false);
    }
  };
  const stop = () => { void api().request('scripts.stop', {}).catch((error: unknown) => toast(errorText(error), 'error')); };
  const pause = () => { void api().request('scripts.pause', {}).catch((error: unknown) => toast(errorText(error), 'error')); };
  const resume = () => { void api().request('scripts.resume', { text: '' }).catch((error: unknown) => toast(errorText(error), 'error')); };
  const opt = (patch: Partial<FrlgRunOptions>) => setRunOptions((current) => ({ ...current, ...patch }));

  if (loadError) return <div className="page frlg"><div className="callout warn" role="alert">读取火红叶绿选项失败：{loadError}</div></div>;
  if (!options) return <div className="page frlg"><div className="row dim"><Spinner />读取选项…</div></div>;

  const target = plan?.target;
  const ivs = target ? [target.ivs.hp, target.ivs.attack, target.ivs.defense, target.ivs.sp_attack, target.ivs.sp_defense, target.ivs.speed] : [];
  return (
    <div className="page frlg" data-testid="frlg-page">
      <div className="page-h"><h1>一键乱数</h1></div>
      <div className="frlg-cols">
        <section className="card">
          <div className="card-b col" style={{ gap: 10 }}>
            <h2 className="gsec-t">目标</h2>
            <div className="lrow">{rowKey('游戏版本')}
              <select className="sel soft" aria-label="游戏版本" value={request.game} onChange={(e) => setGame(e.target.value)}>
                {options.games.map((game) => <option key={game} value={game}>{GAME_LABEL[game] ?? game}</option>)}
              </select>
            </div>
            <div className="lrow">{rowKey('遭遇方式')}
              <Seg value={wild ? 'wild' : 'static'} onChange={setKind} options={[{ v: 'static', l: '定点' }, { v: 'wild', l: '野生' }]} label="遭遇方式" />
            </div>
            {wild ? (
              <>
                <div className="lrow">{rowKey('地点')}
                  <SearchSelect value={request.location} options={locationOptions} onChange={setLocation} placeholder="地点名称" testId="frlg-location" ariaLabel="地点" />
                </div>
                <div className="lrow">{rowKey('遇敌方式')}
                  <select className="sel soft" aria-label="遇敌方式" value={request.category} onChange={(e) => setCategory(e.target.value)}>
                    {categoryRows.map((row) => <option key={row.category} value={row.category}>{WILD_LABEL[row.category] ?? row.category}</option>)}
                  </select>
                </div>
              </>
            ) : (
              <div className="lrow">{rowKey('类别')}
                <select className="sel soft" aria-label="类别" value={request.category} onChange={(e) => setCategory(e.target.value)}>
                  {staticCategories.map((category) => <option key={category} value={category}>{STATIC_LABEL[category] ?? category}</option>)}
                </select>
              </div>
            )}
            <div className="lrow">{rowKey('宝可梦')}
              <SearchSelect value={request.pokemon} options={pokemonOptions} onChange={(pokemon) => edit({ pokemon })} placeholder="名称" testId="frlg-pokemon" ariaLabel="宝可梦" />
            </div>
            <div className="lrow">{rowKey('表 ID / 里 ID', '存档的 TID 和 SID，决定是否闪光。')}
              <span className="row">
                <NumInput aria-label="TID" value={request.tid} min={0} max={65535} width={84} onChange={(tid) => edit({ tid })} />
                <NumInput aria-label="SID" value={request.sid} min={0} max={65535} width={84} onChange={(sid) => edit({ sid })} />
              </span>
            </div>
            <h2 className="gsec-t">筛选</h2>
            <div className="frlg-ivs">
              {STATS.map((name, i) => (
                <label key={name} className="col">
                  <span className="dim">{name}</span>
                  <span className="row">
                    <NumInput aria-label={`${name} 最小`} value={request.ivMin[i]} min={0} max={31} width={52} onChange={(v) => edit({ ivMin: request.ivMin.map((x, j) => (j === i ? v : x)) })} />
                    <NumInput aria-label={`${name} 最大`} value={request.ivMax[i]} min={0} max={31} width={52} onChange={(v) => edit({ ivMax: request.ivMax.map((x, j) => (j === i ? v : x)) })} />
                  </span>
                </label>
              ))}
            </div>
            <div className="lrow">{rowKey('闪光')}
              <select className="sel soft" aria-label="闪光" value={request.shiny} onChange={(e) => edit({ shiny: e.target.value })}>
                {options.shininess.map((value) => <option key={value} value={value}>{SHINY_LABEL[value] ?? value}</option>)}
              </select>
            </div>
            <div className="lrow">{rowKey('性格')}
              <SearchSelect value={request.nature} options={natureOptions} onChange={(nature) => edit({ nature })} placeholder="性格" testId="frlg-nature" ariaLabel="性格" />
            </div>
            <div className="lrow">{rowKey('性别')}
              <select className="sel soft" aria-label="性别" value={request.gender} onChange={(e) => edit({ gender: e.target.value })}>
                {['Any', ...options.genders].map((value) => <option key={value} value={value}>{{ Any: '不限', M: '雄', F: '雌', '-': '无性别' }[value] ?? value}</option>)}
              </select>
            </div>
            <div className="lrow">{rowKey('觉醒力量')}
              <select className="sel soft" aria-label="觉醒力量" value={request.hiddenType} onChange={(e) => edit({ hiddenType: e.target.value })}>
                {['Any', ...options.hiddenTypes].map((value) => <option key={value} value={value}>{value === 'Any' ? '不限' : value}</option>)}
              </select>
            </div>
            <div className="lrow">{rowKey('帧数范围', '原版默认 0 至 100000。')}
              <span className="row">
                <NumInput aria-label="最小帧数" value={request.minAdvances} min={0} max={10000000} width={96} onChange={(minAdvances) => edit({ minAdvances })} />
                <NumInput aria-label="最大帧数" value={request.maxAdvances} min={0} max={10000000} width={96} onChange={(maxAdvances) => edit({ maxAdvances })} />
              </span>
            </div>
            <div className="lrow">{rowKey('Seed 模式', japanese(request.game) ? '日版只有模式 0。' : '自动选启动等待最短的模式。')}
              <select className="sel soft" aria-label="Seed 模式" value={request.seedMode ?? ''} onChange={(e) => edit({ seedMode: e.target.value === '' ? null : Number(e.target.value) })}>
                <option value="">自动</option>
                {(japanese(request.game) ? [0] : [0, 1, 2, 3, 4, 5, 6, 7, 8, 9]).map((mode) => <option key={mode} value={mode}>{mode}</option>)}
              </select>
            </div>
            <Switch label="指定 Seed 与帧数" hint="跳过搜索，直接用已知的初始 Seed 和帧数生成方案。" checked={!!request.directMode} onChange={(directMode) => edit({ directMode })} testId="frlg-direct" />
            {request.directMode && (
              <div className="lrow">{rowKey('初始 Seed / 帧数')}
                <span className="row">
                  <input className="inp mono" aria-label="初始 Seed" placeholder="四位十六进制" style={{ width: 96 }} value={request.directSeed ?? ''} onChange={(e) => edit({ directSeed: e.target.value.toUpperCase() })} />
                  <NumInput aria-label="目标帧数" value={request.directAdvances ?? 0} min={0} max={10000000} width={96} onChange={(directAdvances) => edit({ directAdvances })} />
                </span>
              </div>
            )}
            <div className="row wrap">
              <button className="btn primary" data-testid="frlg-plan" disabled={planning || !request.pokemon} onClick={search}>{planning ? <Spinner /> : <I.hunt s={14} />}搜索方案</button>
              {planning && <button className="btn" onClick={cancel}>取消</button>}
            </div>
            {planError && <div className="callout warn" role="alert">{planError}</div>}
          </div>
        </section>

        <section className="card">
          <div className="card-b col" style={{ gap: 10 }}>
            <h2 className="gsec-t">方案</h2>
            {!plan && <div className="dim">搜索后在这里显示初始 Seed、帧数和目标个体。</div>}
            {plan && (
              <div className="col" style={{ gap: 6 }} data-testid="frlg-result">
                <div className="frlg-kv"><span>初始 Seed</span><b className="mono">{plan.initial_seed.seed}</b></div>
                <div className="frlg-kv"><span>目标帧数</span><b className="num">{plan.initial_seed.advances}</b></div>
                <div className="frlg-kv"><span>Seed 模式</span><b>{plan.seedMode ?? '—'}</b></div>
                <div className="frlg-kv"><span>预计用时</span><b className="mono">{plan.initial_seed.total_time}</b></div>
                {target?.pid && (
                  <>
                    <div className="frlg-kv"><span>PID</span><b className="mono">{target.pid}</b></div>
                    <div className="frlg-kv"><span>性格 / 闪光</span><b>{target.nature} / {target.shiny}</b></div>
                    <div className="frlg-kv"><span>个体值</span><b className="mono">{ivs.join(' / ')}</b></div>
                  </>
                )}
                <div className={'callout ' + (plan.route_support.can_start ? '' : 'warn')}>{plan.route_support.summary}</div>
                {plan.warnings.map((warning) => <div key={warning} className="dim">{warning}</div>)}
              </div>
            )}

            <h2 className="gsec-t">运行</h2>
            <div className="lrow">{rowKey('脚本包目录', '原版 2.0 脚本包（含两个入口、lib 和 ImgLabel）所在目录。')}
              <span className="row grow">
                <input className="inp grow" aria-label="脚本包目录" value={packageDir} onChange={(e) => setPackageDir(e.target.value)} onBlur={() => void checkPackage(packageDir)} placeholder="例如 D:\NS火叶全自动一键乱数2.0" />
                <button className="btn sm" onClick={() => { void checkPackage(packageDir); save(); }}>检查</button>
              </span>
            </div>
            {pkg && (pkg.problem
              ? <div className="callout warn" role="alert">{pkg.problem}</div>
              : <div className="dim">脚本包可用：{pkg.libraries} 个库，{pkg.labels} 个标签。</div>)}
            <div className="lrow">{rowKey('入口')}
              <Seg value={entry} onChange={setEntry} options={[{ v: 'formal', l: '正式版' }, { v: 'timeline', l: '时间轴版' }]} label="入口" />
            </div>
            <div className="lrow">{rowKey('Seed 校准方案', '0 为原版 12 轮众数；1 为实验性的锁定细调。')}
              <Seg value={runOptions.seedCalibrationScheme ?? 0} onChange={(seedCalibrationScheme) => opt({ seedCalibrationScheme })} options={[{ v: 0, l: '原始众数' }, { v: 1, l: '锁定细调' }]} label="Seed 校准方案" />
            </div>
            <div className="lrow">{rowKey('Seed 启动方案')}
              <Seg value={runOptions.seedStartupScheme ?? 0} onChange={(seedStartupScheme) => opt({ seedStartupScheme })} options={[{ v: 0, l: 'HOME_BUFFER' }, { v: 1, l: '固定 HOME' }]} label="Seed 启动方案" />
            </div>
            <div className="lrow">{rowKey('帧奇偶修正')}
              <Seg value={runOptions.frameParityScheme ?? 1} onChange={(frameParityScheme) => opt({ frameParityScheme })} options={[{ v: 0, l: 'F1/F2' }, { v: 1, l: '菜单' }]} label="帧奇偶修正" />
            </div>
            {wild && <Switch label="麻痹" checked={!!runOptions.paralysis} onChange={(paralysis) => opt({ paralysis })} />}
            {wild && <Switch label="点到为止" checked={!!runOptions.falseSwipe} onChange={(falseSwipe) => opt({ falseSwipe })} />}
            {wild && <Switch label="道具乱数模式" checked={!!runOptions.itemRngMode} onChange={(itemRngMode) => opt({ itemRngMode })} />}
            <Switch label="出闪后继续抓捕" checked={!!runOptions.continueCaptureAfterShiny} onChange={(continueCaptureAfterShiny) => opt({ continueCaptureAfterShiny })} />
            <Switch label="非目标闪光时停止" checked={runOptions.stopOnNonTargetShiny ?? true} onChange={(stopOnNonTargetShiny) => opt({ stopOnNonTargetShiny })} />
            <Switch label="出闪自动录像" checked={!!runOptions.recordShinyVideo} onChange={(recordShinyVideo) => opt({ recordShinyVideo })} />
            <Switch label="HOME_BUFFER 低分自适应" hint="只接受连续稳定的唯一最高分，默认关闭。" checked={!!runOptions.homeBufferAdaptiveThreshold} onChange={(homeBufferAdaptiveThreshold) => opt({ homeBufferAdaptiveThreshold })} />
            <Switch label="命中后更新预校准" hint="只在完整命中目标后保存，按版本、机型、Seed 模式、启动方案、入口和流程分开记录。" checked={!!runOptions.updatePrecalibration} onChange={(updatePrecalibration) => opt({ updatePrecalibration })} />
            <Switch label="完整调试日志" checked={(runOptions.debugLogOutput ?? 1) === 1} onChange={(on) => opt({ debugLogOutput: on ? 1 : 0 })} />
            <Switch label="标签故障保护" hint="识图阶段超时或脚本报告失败时立即停止并归中，默认关闭。" checked={supervision} onChange={setSupervision} />
            <div className="row wrap">
              {!running && <button className="btn primary" data-testid="frlg-run" disabled={starting || !!blocker} title={blocker || undefined} onClick={start}>{starting ? <Spinner /> : <I.play s={13} />}生成并运行</button>}
              {script.status === 'running' && <button className="btn" onClick={pause}>暂停</button>}
              {script.status === 'paused' && <button className="btn" onClick={resume}><I.play s={13} />继续</button>}
              {running && <button className="btn danger" onClick={stop}><I.stop s={12} />停止</button>}
              {!running && blocker && <span className="dim">{blocker}</span>}
            </div>
            {running && <div className="dim">运行中{script.line ? `：第 ${script.line} 行` : ''}{script.file ? `（${script.file}）` : ''}。日志里可看到脚本的阶段输出。</div>}
            {script.error && <div className="callout warn" role="alert">{script.error.file}:{script.error.line} {script.error.message}</div>}
            {runError && <div className="callout warn" role="alert">{runError}</div>}
            {project && <div className="dim mono frlg-project">工程：{project}</div>}
          </div>
        </section>
      </div>
    </div>
  );
}
