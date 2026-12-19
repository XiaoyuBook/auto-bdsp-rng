import { useEffect, useMemo, useRef, useState } from 'react';
import type { FrlgEntry, FrlgOptions, FrlgPackageInfo, FrlgPlan, FrlgPlanRequest, FrlgRunOptions, FrlgRunSupport, FrlgSettings } from '../contract/types';
import { errorText } from '../lib/frames';
import { api, setState, toast, useStore } from '../store';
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
/** 闪光筛选的中文含义（原版界面文字）。个体结果的分类另见 SHINY_RESULT_LABEL。 */
const SHINY_FILTER_LABEL: Record<string, string> = { Any: '不限', Star: '星形闪光', Square: '方形闪光', 'Star/Square': '星形或方形闪光' };
const SHINY_RESULT_LABEL: Record<string, string> = { None: '不闪', Star: '星闪', Square: '方闪' };
const ANY = { value: 'Any', label: '不限' };

const DEFAULT_REQUEST: FrlgPlanRequest = {
  game: 'fr_nx', tid: 0, sid: 0, method: 'Static 1', category: 'Legend', location: '', pokemon: 'Mewtwo',
  maxAdvances: 100000, minAdvances: 3000, ivMin: [0, 0, 0, 0, 0, 0], ivMax: [31, 31, 31, 31, 31, 31],
  shiny: 'Star/Square', nature: 'Any', gender: 'Any', ability: 'Any', hiddenType: 'Any', seedMode: null,
  directMode: false, directSeed: null, directAdvances: null,
};
const DEFAULT_OPTIONS: FrlgRunOptions = {
  paralysis: false, falseSwipe: false, continueCaptureAfterShiny: false, homeBufferAdaptiveThreshold: false,
  seedStartupScheme: 0, seedCalibrationScheme: 0, itemRngMode: false, partyEmptySlots: 1, debugLogOutput: 1,
  frameParityScheme: 1, mysteryGiftEnabled: false, recordShinyVideo: false, stopOnNonTargetShiny: true, updatePrecalibration: false,
};

const isWild = (method: string) => method.includes('Wild');
const version = (game: string): 'fr' | 'lg' => (game.startsWith('lg') ? 'lg' : 'fr');
const japanese = (game: string) => game.includes('_jpn_');

/** 日版只有模式 0；切到日版时清掉其他模式，避免隐藏的非零模式进入搜索。 */
export function withGame(request: FrlgPlanRequest, game: string): FrlgPlanRequest {
  const seedMode = japanese(game) && request.seedMode !== 0 ? null : request.seedMode;
  return { ...request, game, seedMode };
}

/** 搜索前按目标预判有效选项（与后端 `run_support` 一致）；搜到方案后以方案返回的为准。 */
export function localRunSupport(request: FrlgPlanRequest, catalog: Pick<FrlgOptions, 'species' | 'captureSpecies'>): FrlgRunSupport {
  const wild = isWild(request.method);
  const id = catalog.species.indexOf(request.pokemon);
  const reason = japanese(request.game) ? '日版目前只支持搜索方案，自动运行（日版御三家模式 10）尚未接入' : null;
  return { canRun: reason === null, reason, captureOptions: wild || catalog.captureSpecies.includes(id), itemRngMode: wild };
}

/** 开关「指定 Seed 与帧数」：三节形态筛选在直连模式下隐藏且不适用，一并清掉；帧数从界面显示的值开始，不留 null。 */
export function withDirectMode(request: FrlgPlanRequest, directMode: boolean): FrlgPlanRequest {
  if (!directMode) return { ...request, directMode };
  return { ...request, directMode, dunsparceThreeSegment: false, directAdvances: request.directAdvances ?? 0 };
}

/** 读回已保存的请求：补齐默认值，去掉界面已不提供的筛选与隐藏后不适用的字段，让界面显示与提交一致。 */
export function restoredRequest(saved: Partial<FrlgPlanRequest>, shinyFilters: string[]): FrlgPlanRequest {
  const request = { ...DEFAULT_REQUEST, ...saved };
  // 旧版页面曾把结果分类 None（只要非闪）当作筛选项，现只提供原版的四项。
  if (!shinyFilters.includes(request.shiny)) request.shiny = 'Any';
  if (!isWild(request.method) || request.pokemon !== 'Dunsparce') request.dunsparceThreeSegment = false;
  return request.directMode ? withDirectMode(request, true) : request;
}

/** 启动按钮的阻塞原因；空串表示可以启动。资格检查还没返回当前组合的结论时也算阻塞（FR-41）。 */
export function runBlocker(input: {
  plan: FrlgPlan | null; pkg: FrlgPackageInfo | null; entry: FrlgEntry; eligibilityKey: string;
  eligibility: { key: string; reason: string | null } | null; devicesReady: boolean; running: boolean;
}): string {
  const { plan, pkg, entry, eligibilityKey, eligibility, devicesReady, running } = input;
  if (!plan) return '先搜索方案';
  if (!plan.runSupport.canRun) return plan.runSupport.reason ?? plan.route_support.summary;
  if (!pkg || pkg.problem) return pkg?.problem ?? '先填写并检查脚本包目录';
  if (entry === 'formal' && !pkg.formal) return '脚本包缺少正式版入口';
  if (entry === 'timeline' && !pkg.timeline) return '脚本包缺少时间轴版入口';
  if (eligibilityKey && eligibility?.key !== eligibilityKey) return '正在检查脚本包能否运行此方案…';
  if (eligibility?.reason) return `所选脚本包不能运行此方案：${eligibility.reason}`;
  if (!devicesReady) return '先连接视频源和伊机控';
  return running ? '已有脚本在运行' : '';
}

/** 设置保存逐个发出：后一次在前一次返回后才发，保证后端按点击顺序落盘（FR-41）。 */
export function serialSaver(send: (patch: FrlgSettings) => Promise<unknown>, onError: (error: unknown) => void) {
  let tail: Promise<void> = Promise.resolve();
  return (patch: FrlgSettings): Promise<void> => {
    tail = tail.then(() => send(patch)).then(() => {}, onError);
    return tail;
  };
}
const saveSettings = serialSaver(
  (settings) => api().request('frlg.saveSettings', { settings }),
  (error) => toast(`设置未保存：${errorText(error)}`, 'error', 6000),
);

/** 去掉对该方案无效的选项，界面隐藏的旧值不随运行提交。 */
export function applicableOptions(options: FrlgRunOptions, support: FrlgRunSupport): FrlgRunOptions {
  const next = { ...options };
  if (!support.captureOptions) { next.paralysis = false; next.falseSwipe = false; }
  if (!support.itemRngMode) next.itemRngMode = false;
  if (!next.itemRngMode) next.partyEmptySlots = 1;
  if (next.mysteryGiftEnabled) next.frameParityScheme = 1;
  return next;
}

/** 启动时提交的是本方案适用的选项，保存的是玩家的完整选择：隐藏的选项（如野生的道具乱数）不因跑了一次定点而被清零（FR-41）。 */
export function startOptions(options: FrlgRunOptions, support: FrlgRunSupport): { run: FrlgRunOptions; saved: FrlgRunOptions } {
  return { run: applicableOptions(options, support), saved: { ...options } };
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
  const [eligibility, setEligibility] = useState<{ key: string; reason: string | null } | null>(null);
  const revision = useRef(0);
  const packageCheck = useRef(0);
  /** 进行中的包检：离开输入框与点「检查」赶在一起时共用同一次请求。 */
  const pendingCheck = useRef<{ dir: string; at: number; result: Promise<FrlgPackageInfo> } | null>(null);
  /** 已保存的设置只在本页第一次读到时填入；重连只刷新选项并作废旧方案，不覆盖正在编辑的草稿。 */
  const restored = useRef(false);
  const packageDirNow = useRef(packageDir);
  packageDirNow.current = packageDir;
  const planningNow = useRef(false);
  planningNow.current = planning;

  useEffect(() => {
    if (!connected) return;
    let active = true;
    // 连接（含重连）后旧方案编号在后端可能已失效：作废方案并让迟到的搜索结果失效（FR-41）。
    revision.current += 1;
    setPlan(null);
    setPlanError('');
    Promise.all([api().request('frlg.options', {}), api().request('frlg.settings', {})]).then(([loaded, settings]) => {
      if (!active) return;
      setOptions(loaded);
      setLoadError('');
      if (restored.current) {
        if (packageDirNow.current.trim()) void checkPackage(packageDirNow.current, () => active);
        return;
      }
      restored.current = true;
      if (settings.request) setRequest(restoredRequest(settings.request, loaded.shinyFilters));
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
  // 离开本页时取消还在进行的搜索，后台不再白算。
  useEffect(() => () => { if (planningNow.current) void api().request('frlg.cancelPlan', {}).catch(() => {}); }, []);

  // 只在明确的操作之后保存：成功启动后保存本次启动用的配置，检查通过后保存脚本包目录。失败要让玩家看到。
  const save = (patch: FrlgSettings) => { void saveSettings(patch); };

  async function checkPackage(dir: string, alive: () => boolean = () => true, remember = false) {
    const trimmed = dir.trim();
    if (!trimmed) { packageCheck.current += 1; setPkg(null); return; }
    // 换目录或重复检查时，丢弃迟到的旧结果；同一目录的检查还在进行时沿用它，不重复全量包检。
    let check = pendingCheck.current;
    if (!check || check.dir !== trimmed || check.at !== packageCheck.current) {
      const at = ++packageCheck.current;
      const result = api().request('frlg.package', { packageDir: trimmed }).then(
        (info) => info,
        (error: unknown): FrlgPackageInfo => ({ dir: trimmed, formal: false, timeline: false, libraries: 0, labels: 0, problem: errorText(error) }),
      );
      check = { dir: trimmed, at, result };
      pendingCheck.current = check;
      void result.finally(() => { if (pendingCheck.current === check) pendingCheck.current = null; });
    }
    const info = await check.result;
    if (!alive() || packageCheck.current !== check.at) return;
    setPkg(info);
    if (remember && !info.problem) save({ packageDir: trimmed });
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
  const speciesId = options ? options.species.indexOf(request.pokemon) : -1;
  const abilityOptions = speciesId > 0 ? options?.abilities[speciesId] ?? [] : [];
  const support = plan?.runSupport ?? (options ? localRunSupport(request, options) : null);

  const setKind = (kind: 'static' | 'wild') => {
    if (kind === 'wild') {
      const row = wildRows[0];
      edit({ method: 'All Wild Methods', location: row?.location ?? '', category: row?.category ?? 'Grass', pokemon: row ? options?.species[row.species[0]] ?? '' : '', ability: 'Any', dunsparceThreeSegment: false });
    } else {
      const category = 'Legend';
      edit({ method: 'Static 1', location: '', category, pokemon: options?.statics[ver][category]?.[0] ?? '', ability: 'Any', dunsparceThreeSegment: false });
    }
  };
  const setGame = (game: string) => {
    const next = version(game);
    const seedMode = withGame(request, game).seedMode;
    if (next === ver) return edit({ game, seedMode });
    // 换版本后目标与地点可能不存在，回到该版本的第一个可选项。
    if (wild) {
      const row = options?.wild[next][0];
      edit({ game, seedMode, location: row?.location ?? '', category: row?.category ?? 'Grass', pokemon: row ? options?.species[row.species[0]] ?? '' : '', ability: 'Any', dunsparceThreeSegment: false });
    } else {
      edit({ game, seedMode, pokemon: options?.statics[next][request.category]?.[0] ?? '', ability: 'Any', dunsparceThreeSegment: false });
    }
  };
  // 换目标后特性与三节形态筛选不再适用。
  const setPokemon = (pokemon: string) => edit({ pokemon, ability: 'Any', dunsparceThreeSegment: false });
  const setLocation = (location: string) => {
    const row = wildRows.find((item) => item.location === location);
    edit({ location, category: row?.category ?? '', pokemon: row ? options?.species[row.species[0]] ?? '' : '', ability: 'Any', dunsparceThreeSegment: false });
  };
  const setCategory = (category: string) => {
    if (wild) {
      const row = categoryRows.find((item) => item.category === category);
      edit({ category, pokemon: row ? options?.species[row.species[0]] ?? '' : '', ability: 'Any', dunsparceThreeSegment: false });
    } else {
      edit({ category, pokemon: options?.statics[ver][category]?.[0] ?? '', ability: 'Any', dunsparceThreeSegment: false });
    }
  };

  const search = async () => {
    const at = revision.current;
    setPlanning(true);
    setPlanError('');
    setPlan(null);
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
  // 路线支持来自方案；所选脚本包对该方案的运行资格（如脚本自己的搜索下界）另行检查，与启动用同一判定。
  const eligibilityKey = plan && pkg && !pkg.problem
    ? JSON.stringify([plan.planId, packageDir.trim(), entry, applicableOptions(runOptions, plan.runSupport)]) : '';
  useEffect(() => {
    if (!eligibilityKey || !plan) return;
    let active = true;
    api().request('frlg.eligibility', {
      packageDir: packageDir.trim(), entry, request, planId: plan.planId, options: applicableOptions(runOptions, plan.runSupport),
    }).then((result) => { if (active) setEligibility({ key: eligibilityKey, reason: result.canRun ? null : result.reason }); })
      .catch((error: unknown) => { if (active) setEligibility({ key: eligibilityKey, reason: errorText(error) }); });
    return () => { active = false; };
  }, [eligibilityKey]);
  const blocker = runBlocker({ plan, pkg, entry, eligibilityKey, eligibility, devicesReady, running });
  const stopping = script.status === 'stopping';
  const start = async () => {
    if (!plan || blocker) return;
    setStarting(true);
    // 请求发出到后端登记准备期之间，侧栏也要锁住游戏切换（FR-34）。
    setState(() => ({ frlgStarting: true }));
    setRunError('');
    const { run: options, saved } = startOptions(runOptions, plan.runSupport);
    try {
      // 运行沿用搜索得到的方案（按编号），不改写成指定 Seed 重新规划。
      const result = await api().request('frlg.run', {
        packageDir: packageDir.trim(), entry, request, planId: plan.planId, options, supervision,
      });
      setProject(result.project);
      toast('已生成工程并开始运行', 'good');
      save({ packageDir: packageDir.trim(), request, options: saved, entry, supervision });
    } catch (error) {
      setRunError(errorText(error));
    } finally {
      setStarting(false);
      setState(() => ({ frlgStarting: false }));
    }
  };
  const stop = () => { void api().request('scripts.stop', {}).catch((error: unknown) => toast(errorText(error), 'error')); };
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
              <SearchSelect value={request.pokemon} options={pokemonOptions} onChange={setPokemon} placeholder="名称" testId="frlg-pokemon" ariaLabel="宝可梦" />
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
                {options.shinyFilters.map((value) => <option key={value} value={value}>{SHINY_FILTER_LABEL[value] ?? value}</option>)}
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
            <div className="lrow">{rowKey('特性')}
              <select className="sel soft" aria-label="特性" value={request.ability} disabled={abilityOptions.length === 0} onChange={(e) => edit({ ability: e.target.value })}>
                {['Any', ...abilityOptions].map((value) => <option key={value} value={value}>{value === 'Any' ? '不限' : options.abilityZh[value] ?? value}</option>)}
              </select>
            </div>
            {wild && request.pokemon === 'Dunsparce' && !request.directMode && (
              <Switch label="可进化为三节形态" hint="只保留 PID 为 100 的倍数的土龙弟弟。" checked={!!request.dunsparceThreeSegment} onChange={(dunsparceThreeSegment) => edit({ dunsparceThreeSegment })} />
            )}
            <div className="lrow">{rowKey('觉醒力量')}
              <select className="sel soft" aria-label="觉醒力量" value={request.hiddenType} onChange={(e) => edit({ hiddenType: e.target.value })}>
                {['Any', ...options.hiddenTypes].map((value) => <option key={value} value={value}>{value === 'Any' ? '不限' : value}</option>)}
              </select>
            </div>
            <div className="lrow">{rowKey('帧数范围', '原版默认 3000 至 100000。2.0 脚本以目标帧减 100 作为搜索下界，目标帧低于 100 时无法运行。')}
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
            <Switch label="指定 Seed 与帧数" hint="跳过搜索，直接用已知的初始 Seed 和帧数生成方案。" checked={!!request.directMode} onChange={(directMode) => edit(withDirectMode(request, directMode))} testId="frlg-direct" />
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
                    <div className="frlg-kv"><span>性格 / 闪光</span><b>{target.nature} / {SHINY_RESULT_LABEL[target.shiny] ?? target.shiny}</b></div>
                    <div className="frlg-kv"><span>个体值</span><b className="mono">{ivs.join(' / ')}</b></div>
                  </>
                )}
                <div className={'callout ' + (plan.route_support.can_start ? '' : 'warn')}>{plan.route_support.summary}</div>
                {!plan.runSupport.canRun && plan.runSupport.reason && plan.runSupport.reason !== plan.route_support.summary && <div className="callout warn">{plan.runSupport.reason}</div>}
                {plan.warnings.map((warning) => <div key={warning} className="dim">{warning}</div>)}
              </div>
            )}

            <h2 className="gsec-t">运行</h2>
            <div className="lrow">{rowKey('脚本包目录', '原版 2.0 脚本包（含两个入口、lib 和 ImgLabel）所在目录。')}
              <span className="row grow">
                <input className="inp grow" aria-label="脚本包目录" value={packageDir} onChange={(e) => { setPackageDir(e.target.value); packageCheck.current += 1; setPkg(null); }} onBlur={() => { if (packageDir.trim() !== pkg?.dir) void checkPackage(packageDir); }} placeholder="例如 D:\NS火叶全自动一键乱数2.0" />
                <button className="btn sm" onClick={() => void checkPackage(packageDir, () => true, true)}>检查</button>
              </span>
            </div>
            {pkg && (pkg.problem
              ? <div className="callout warn" role="alert">{pkg.problem}</div>
              : <div className="dim">脚本包可用{pkg.version ? `（${pkg.version}）` : ''}：{pkg.libraries} 个库，{pkg.labels} 个标签。</div>)}
            {pkg && !pkg.problem && (pkg.warnings ?? []).map((warning) => <div key={warning} className="callout warn">{warning}</div>)}
            <div className="lrow">{rowKey('入口')}
              <Seg value={entry} onChange={setEntry} options={[{ v: 'formal', l: '正式版' }, { v: 'timeline', l: '时间轴版' }]} label="入口" />
            </div>
            <div className="lrow">{rowKey('Seed 校准方案', '0 为原版 12 轮众数；1 为实验性的锁定细调。')}
              <Seg value={runOptions.seedCalibrationScheme ?? 0} onChange={(seedCalibrationScheme) => opt({ seedCalibrationScheme })} options={[{ v: 0, l: '原始众数' }, { v: 1, l: '锁定细调' }]} label="Seed 校准方案" />
            </div>
            <div className="lrow">{rowKey('Seed 启动方案')}
              <Seg value={runOptions.seedStartupScheme ?? 0} onChange={(seedStartupScheme) => opt({ seedStartupScheme })} options={[{ v: 0, l: 'HOME_BUFFER' }, { v: 1, l: '固定 HOME' }]} label="Seed 启动方案" />
            </div>
            <Switch label="存档已开启神秘礼物" hint="开启后帧奇偶修正只能用菜单方案，预校准的帧修正也单独记录。" checked={!!runOptions.mysteryGiftEnabled} onChange={(mysteryGiftEnabled) => opt(mysteryGiftEnabled ? { mysteryGiftEnabled, frameParityScheme: 1 } : { mysteryGiftEnabled })} />
            <div className="lrow">{rowKey('帧奇偶修正')}
              <Seg value={runOptions.mysteryGiftEnabled ? 1 : runOptions.frameParityScheme ?? 1} disabled={!!runOptions.mysteryGiftEnabled} onChange={(frameParityScheme) => opt({ frameParityScheme })} options={[{ v: 0, l: 'F1/F2' }, { v: 1, l: '菜单' }]} label="帧奇偶修正" />
            </div>
            {support?.captureOptions && <Switch label="麻痹" checked={!!runOptions.paralysis} onChange={(paralysis) => opt({ paralysis })} />}
            {support?.captureOptions && <Switch label="点到为止" checked={!!runOptions.falseSwipe} onChange={(falseSwipe) => opt({ falseSwipe })} />}
            {support?.itemRngMode && <Switch label="道具乱数模式" checked={!!runOptions.itemRngMode} onChange={(itemRngMode) => opt({ itemRngMode })} />}
            {support?.itemRngMode && runOptions.itemRngMode && (
              <div className="lrow">{rowKey('队伍空位', '脚本会保存同样数量的携带道具目标。')}
                <NumInput aria-label="队伍空位" value={runOptions.partyEmptySlots ?? 1} min={1} max={5} width={64} onChange={(partyEmptySlots) => opt({ partyEmptySlots })} />
              </div>
            )}
            <Switch label="出闪后继续抓捕" checked={!!runOptions.continueCaptureAfterShiny} onChange={(continueCaptureAfterShiny) => opt({ continueCaptureAfterShiny })} />
            <Switch label="非目标闪光时停止" checked={runOptions.stopOnNonTargetShiny ?? true} onChange={(stopOnNonTargetShiny) => opt({ stopOnNonTargetShiny })} />
            <Switch label="出闪自动录像" checked={!!runOptions.recordShinyVideo} onChange={(recordShinyVideo) => opt({ recordShinyVideo })} />
            <Switch label="HOME_BUFFER 低分自适应" hint="只接受连续稳定的唯一最高分，默认关闭。" checked={!!runOptions.homeBufferAdaptiveThreshold} onChange={(homeBufferAdaptiveThreshold) => opt({ homeBufferAdaptiveThreshold })} />
            <Switch label="命中后更新预校准" hint="只在完整命中目标后保存，按版本、机型、Seed 模式、启动方案、入口和流程分开记录；帧修正另按帧奇偶方案和神秘礼物分开。" checked={!!runOptions.updatePrecalibration} onChange={(updatePrecalibration) => opt({ updatePrecalibration })} />
            <Switch label="完整调试日志" checked={(runOptions.debugLogOutput ?? 1) === 1} onChange={(on) => opt({ debugLogOutput: on ? 1 : 0 })} />
            <Switch label="标签故障保护" hint="识图阶段超时或脚本报告失败时立即停止并归中，默认关闭。" checked={supervision} onChange={setSupervision} />
            <div className="row wrap">
              {!running && <button className="btn primary" data-testid="frlg-run" disabled={starting || !!blocker} title={blocker || undefined} onClick={start}>{starting ? <Spinner /> : <I.play s={13} />}生成并运行</button>}
              {(running || starting) && <button className="btn danger" data-testid="frlg-stop" disabled={stopping} onClick={stop}>{stopping ? <><Spinner />正在停止…</> : <><I.stop s={12} />停止</>}</button>}
              {!running && blocker && <span className="dim">{blocker}</span>}
            </div>
            {starting && !running && <div className="dim">正在生成工程，停止后不会启动。</div>}
            {running && <div className="dim">运行中{script.line ? `：第 ${script.line} 行` : ''}{script.file ? `（${script.file}）` : ''}。流程按毫秒定 Seed，只能停止不能暂停；日志里可看到脚本的阶段输出。</div>}
            {script.error && <div className="callout warn" role="alert">{script.error.file}:{script.error.line} {script.error.message}</div>}
            {runError && <div className="callout warn" role="alert">{runError}</div>}
            {project && <div className="dim mono frlg-project">工程：{project}</div>}
          </div>
        </section>
      </div>
    </div>
  );
}
