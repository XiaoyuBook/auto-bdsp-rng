const { candidate } = require('./hunt-search.cjs');

const phases = {
  运行测种脚本: 'seedScript', 捕获Seed: 'capture', 搜索目标: 'search', 决策过帧: 'search',
  运行过帧脚本: 'advance', 运行过场脚本: 'transition', 校正位置: 'correction', 最终校准: 'correction',
  等待触发: 'waitTrigger', 动态调整闪帧: 'waitTrigger', 运行撞闪脚本: 'shiny',
  运行逃跑脚本: 'escape', 反查个体: 'reverse',
};
const labels = {
  user: '已停止', completed: '自动流程完成', reverseGuard: '反查唯一候选为闪光',
  shinyFound: '已判定出闪', starterShiny: '御三家疑似出闪', starterUnknown: '请确认御三家结果',
  sameSeedNoCandidate: '重复捕获相同 Seed', missedTrigger: '错过触发时机',
  deviceLost: '设备已断开', scriptError: '自动流程执行失败',
};

function createHuntEvents({ runId, kind, config, frozen, emit, setCandidates = () => {}, candidateArchive, now = Date.now, hasVideo = () => true }) {
  let summary, last, phase = 'idle', baseAdv = 0, npc = 0, nextDelay = frozen.delay, nextStrategy = frozen.strategy;
  let streamed = false, lockedId, lockedSource, lockedCandidate, guard, interval, terminalKind, timelineId = 0;
  let snapshot, activeSearch, lastReverse, pendingReverse, legacySearch = 0, seedEpoch = 0;
  const species = config.target.species;
  const threshold = frozen.shinyThresholdSec ?? config.shinyThresholdSec;
  const unchecked = threshold === 0 ? 'unknown' : 'notShiny';
  const round = () => summary?.round ?? 0;
  const publishRound = (type = 'round.updated') => emit({ type, summary: structuredClone(summary) });
  function updateRound(values) {
    if (!summary) return;
    Object.assign(summary, values);
    publishRound();
  }
  function timeline(text, kind = 'info', data) {
    if (!round() || !text) return;
    emit({ type: 'timeline', item: { id: ++timelineId, ts: now(), runId, round: round(), phase, kind, text, ...(data ? { data } : {}) } });
  }
  function log(text, level = 'info') {
    if (text) emit({ type: 'log', entry: { runId, ...(round() ? { round: round() } : {}), source: 'hunt', level, text } });
  }
  function end(outcome) {
    if (summary && !summary.endedAt) updateRound({ outcome, endedAt: now() });
  }
  function begin(number) {
    if (number <= round()) return;
    end(unchecked);
    flushReverse();
    finishSearch('completed');
    snapshot = activeSearch = lastReverse = undefined;
    legacySearch = seedEpoch = 0;
    streamed = false;
    lockedId = lockedSource = lockedCandidate = guard = interval = terminalKind = undefined;
    phase = 'idle';
    baseAdv = 0;
    npc = 0;
    summary = { runId, round: number, startedAt: now(), kind, outcome: 'running',
      frozen: { ...frozen, delay: nextDelay, strategy: nextStrategy }, candidateCount: 0, warnings: [], researchCount: 0 };
    publishRound('round.started');
  }
  function makeRow(row, source, tags = []) {
    return { ...candidate(row, round(), species, source === 'sync' ? ['synced', ...tags] : tags), syncSource: source };
  }
  function announceSnapshot() {
    if (candidateArchive && snapshot) emit({ type: 'search.snapshot', snapshot: structuredClone(snapshot) });
  }
  function clearLock() {
    if (!lockedId && summary?.lockedAdv === undefined) return;
    lockedId = lockedCandidate = lockedSource = undefined;
    updateRound({ lockedAdv: undefined });
    emit({ type: 'target.cleared', runId, round: round() });
  }
  function beginSearch(meta) {
    if (!summary || !meta || snapshot?.searchId === meta.searchId) return;
    flushReverse();
    finishSearch('completed');
    clearLock();
    streamed = false;
    lastReverse = undefined;
    const snapshotId = `${runId}:${round()}:${meta.searchId}`;
    const parentSnapshotId = meta.parentSearchId === undefined ? undefined : `${runId}:${round()}:${meta.parentSearchId}`;
    const seed = meta.seed ?? { seed0: summary.seed0, seed1: summary.seed1 };
    snapshot = { snapshotId, runId, round: round(), searchId: meta.searchId, seedEpoch: meta.seedEpoch,
      kind: meta.mode, reason: meta.reason, parentSnapshotId, seed, createdAt: now(),
      status: 'searching', rawCount: 0, reachableCount: 0 };
    activeSearch = candidateArchive?.beginActive(snapshot);
    if (activeSearch) snapshot = activeSearch.meta;
    else if (meta.mode !== 'legacy') setCandidates({ runId, round: round(), rows: [], append: false });
    updateRound({ candidateCount: 0, snapshotId, actualDelay: undefined,
      ...(seed.seed0 && { seed0: seed.seed0, seed1: seed.seed1 }),
      researchCount: summary.researchCount + Number(meta.mode === 'refilter') });
    announceSnapshot();
  }
  function ensureLegacySearch() {
    if (!snapshot || (snapshot.kind === 'legacy' && snapshot.seedEpoch !== seedEpoch)) {
      beginSearch({ searchId: `legacy-${++legacySearch}`, seedEpoch, mode: 'legacy', parentSearchId: snapshot?.searchId });
    }
  }
  function finishSearch(status, lockedRowId) {
    if (!snapshot || snapshot.status !== 'searching') return;
    snapshot = activeSearch ? activeSearch.finish({ status, lockedRowId })
      : { ...snapshot, status, ...(lockedRowId && { lockedRowId }) };
    announceSnapshot();
  }
  function storeRows(items, flags, tags = [], reachable = false) {
    const added = items.map((row, index) => ({ ...makeRow(row, flags?.[index], tags), reachable }));
    const start = snapshot.rawCount;
    if (activeSearch) activeSearch.append(added);
    else setCandidates({ runId, round: round(), rows: added, append: true });
    snapshot.rawCount += added.length;
    if (reachable) snapshot.reachableCount += added.length;
    updateRound({ candidateCount: snapshot.rawCount });
    return start;
  }
  function recordSearchBatch(items, syncSource, { searchId } = {}) {
    if (!summary || !items.length) return;
    if (searchId !== undefined && snapshot?.searchId !== searchId) return;
    ensureLegacySearch();
    if (snapshot.status !== 'searching') return;
    streamed = true;
    return { start: storeRows(items, items.map(() => syncSource)), snapshotId: snapshot.snapshotId };
  }
  function flushReverse(triggered = false, fallback) {
    const batch = pendingReverse ?? fallback;
    pendingReverse = undefined;
    if (batch) return archiveReverse(batch.rows, batch.delays, triggered);
  }
  function archiveReverse(items, delays, triggered) {
    ensureLegacySearch();
    const matchKind = items.length === 1 ? 'unique' : items.length > 1 ? 'multiple' : 'none';
    const rows = items.map(row => makeRow(row, lockedSource));
    const evidence = activeSearch.addEvidence({ matchKind,
      shinyGuardTriggered: triggered, delays, ...(snapshot.lockedRowId && { lockedRowId: snapshot.lockedRowId }), rows });
    lastReverse = { evidenceId: evidence.evidenceId, candidate: evidence.rows[0] };
    return evidence;
  }
  function legacyReverse(items) {
    const matches = items.map(row => {
      const entry = makeRow(row, lockedSource);
      if (entry.id === lockedCandidate?.id) {
        entry.tags = [...lockedCandidate.tags];
        entry.matchedGroups ??= lockedCandidate.matchedGroups;
      }
      entry.tags.push('matched');
      if (items.length === 1) entry.tags.push('unique');
      return entry;
    });
    setCandidates({ runId, round: round(), rows: matches, append: true });
    return matches;
  }
  function history(name, args = []) {
    const [a, b, c, d] = args;
    switch (name) {
      case 'cycle_start': return begin(a);
      case 'seed_captured': {
        const [seed0, seed1] = String(a).split(/\s+/);
        baseAdv = b;
        npc = c ?? 0;
        seedEpoch++;
        flushReverse();
        finishSearch('completed');
        clearLock();
        return updateRound({ seed0, seed1, snapshotId: undefined, candidateCount: 0 });
      }
      case 'search.begin': return beginSearch(a);
      case 'search.batch': {
        if (snapshot?.searchId !== a.searchId) return;
        if (activeSearch) snapshot = activeSearch.markReachable(a.start, a.mask) ?? snapshot;
        else snapshot.reachableCount += Array.from(a.mask).filter(value => value === '1').length;
        return;
      }
      case 'search.finish': {
        if (snapshot?.searchId !== a.searchId) return;
        return finishSearch(a.status, a.lockedRowId);
      }
      case 'candidates_found':
      case 'candidates_refiltered': {
        ensureLegacySearch();
        if (snapshot.kind !== 'legacy') return;
        const researched = name === 'candidates_refiltered';
        if (researched || snapshot.status !== 'searching') {
          beginSearch({ searchId: `legacy-${++legacySearch}`, seedEpoch, mode: 'legacy', parentSearchId: snapshot.searchId });
        }
        if (!streamed) storeRows(a, c, [], true);
        if (researched) updateRound({ researchCount: summary.researchCount + 1 });
        return;
      }
      case 'reverse_result': {
        if (candidateArchive) {
          flushReverse();
          if (a.length === 1 && [1, 2].includes(a[0].shiny)) pendingReverse = { rows: a, delays: b };
          else archiveReverse(a, b, false);
        } else legacyReverse(a);
        updateRound({ actualDelay: b?.length === 1 ? b[0] : undefined });
        timeline(`反查命中 ${a.length} 个候选`, 'result', { matches: a.length });
        return;
      }
      case 'cycle_result':
        interval = typeof b === 'number' ? b : interval;
        terminalKind = a ? 'shiny' : unchecked;
        if (!a) end(unchecked);
        if (Number.isInteger(d)) timeline(`本轮使用 delay ${d}`, 'result');
        return;
      case 'cycle_no_candidate': finishSearch('noCandidate'); return end('noCandidate');
      case 'cycle_restart':
        timeline(String(a), 'warn');
        return end(terminalKind ?? 'noCandidate');
      case 'target_missed':
        timeline('已错过目标触发帧', 'warn', { targetAdv: a, currentAdv: b });
        clearLock();
        return;
      case 'starter_missed':
        terminalKind = 'starterMissed';
        timeline(String(a), 'warn');
        return end('starterMissed');
    }
  }
  function progress(message) {
    const value = message.progress;
    if (value.loop_index > round()) begin(value.loop_index);
    last = value;
    if (value.reverse_unique_shiny && round() && !guard) {
      if (candidateArchive) guard = flushReverse(true, { rows: [value.reverse_unique_shiny] }).rows[0];
      else guard = legacyReverse([value.reverse_unique_shiny])[0];
    }
    if (typeof value.fixed_delay === 'number') nextDelay = value.fixed_delay;
    const nextPhase = value.starter_stage ? 'starterDialog' : value.activity_kind === 'recovery_capture' ? 'reseed' : phases[value.phase];
    if (nextPhase && (nextPhase !== phase || value.log_message) && round()) {
      const changed = nextPhase !== phase;
      phase = nextPhase;
      const label = value.log_message || value.phase;
      emit({ type: 'phase', runId, round: round(), phase, label, attempt: value.attempt_index || undefined });
      if (changed) timeline(label, 'phase');
    }
    if (value.locked_target?.state && round()) {
      lockedSource = value.locked_target.sync_source;
      const entry = makeRow(value.locked_target.state, lockedSource, ['locked']);
      ensureLegacySearch();
      const rowId = value.locked_target.state.snapshotRowId ?? snapshot.lockedRowId;
      const id = candidateArchive ? rowId ?? entry.id : entry.id;
      if (id !== lockedId) {
        lockedId = id;
        if (candidateArchive && rowId) lockedCandidate = activeSearch.lock(rowId) ?? entry;
        else if (candidateArchive) {
          lockedCandidate = entry;
          // Legacy workers may publish their lock before a candidate payload.
          // Keeping the lock card does not require duplicating candidate storage.
        } else {
          lockedCandidate = entry;
          setCandidates({ runId, round: round(), rows: [entry], append: true });
        }
        updateRound({ lockedAdv: lockedCandidate.adv });
        emit({ type: 'target.locked', runId, round: round(), snapshotId: candidateArchive ? snapshot.snapshotId : undefined,
          candidate: lockedCandidate, researched: summary.researchCount > 0 });
      }
    }

    if ([value.current_advances, value.raw_target_advances, value.trigger_advances].every(Number.isFinite) && round()) {
      const advPerSec = Math.max(1, npc + 1) / 1.018;
      const remaining = value.remaining_to_trigger ?? value.trigger_advances - value.current_advances;
      emit({ type: 'progress', progress: { runId, round: round(), at: now(), currentAdv: value.current_advances, baseAdv,
        targetAdv: value.raw_target_advances, triggerAdv: value.trigger_advances, etaMs: Math.max(0, remaining) / advPerSec * 1000, advPerSec } });
    } else if (nextPhase === 'seedScript' || nextPhase === 'search') emit({ type: 'progress.clear', runId });
  }
  function onEvent(message) {
    switch (message.event) {
      case 'progress': return progress(message);
      case 'history': return history(message.name, message.args);
      case 'log': return log(message.message);
      case 'delay':
        nextDelay = message.value;
        return emit({ type: 'delay.estimate', species, nextEstimate: nextDelay, reason: '原生 delay 策略计算' });
      case 'capture':
        if (round()) emit({ type: 'capture.progress', runId, round: round(), done: message.captured, total: message.target, mode: phase === 'correction' ? 'correction' : 'seed' });
        return;
      case 'seed': {
        const [seed0, seed1] = message.seed.seed.pair;
        npc = message.seed.npc;
        baseAdv = message.seed.current_advances;
        return updateRound({ seed0, seed1 });
      }
      case 'shiny':
        if (message.kind === 'result') {
          interval = message.intervalSeconds;
          timeline(`OCR 判闪结果：${({ shiny: '出闪', not_shiny: '未出闪', unknown: '未知' })[message.status] ?? message.status}`, 'result');
          if (phase !== 'ocr') {
            phase = 'ocr';
            emit({ type: 'phase', runId, round: round(), phase, label: 'OCR 判闪' });
          }
        }
        return;
    }
  }
  function report(result, reason) {
    flushReverse();
    finishSearch(result.status === 'stopped' ? 'cancelled' : result.status === 'failed' ? 'failed' : 'completed');
    const detail = reason?.message || result.message || '自动流程完成。';
    const nativeKind = last?.result_kind;
    let code = reason?.code;
    if (!code) {
      if (guard) code = 'reverseGuard';
      else if (nativeKind === 'shiny' || terminalKind === 'shiny') code = kind === 'starter' ? 'starterShiny' : 'shinyFound';
      else if (kind === 'starter' && nativeKind === 'unknown') code = 'starterUnknown';
      else if (nativeKind === 'missed' || terminalKind === 'starterMissed') code = 'missedTrigger';
      else if (result.status === 'failed') {
        if (/连续 3 次捕获到相同 seed/i.test(detail)) code = 'sameSeedNoCandidate';
        else if (kind === 'starter' && (phase === 'starterDialog' || phase === 'ocr')) code = 'starterUnknown';
        else code = 'scriptError';
      } else code = result.status === 'stopped' ? 'user' : 'completed';
    }
    const captured = ['reverseGuard', 'shinyFound', 'starterShiny', 'starterUnknown'].includes(code);
    const outcome = code === 'reverseGuard' ? 'reverseGuard' : captured && code !== 'starterUnknown' ? 'shiny'
      : code === 'starterUnknown' ? 'unknown' : code === 'missedTrigger' ? terminalKind === 'starterMissed' ? 'starterMissed' : 'missed'
        : code === 'completed' ? terminalKind ?? (nativeKind === 'no_candidates' ? 'noCandidate' : nativeKind === 'unknown' ? 'unknown' : unchecked) : 'stopped';
    end(outcome);
    const evidence = [];
    if (guard && code === 'reverseGuard') evidence.push({ label: '反查匹配', value: `唯一候选 · Adv ${guard.adv} · ${guard.shiny === 'square' ? '方闪' : '星闪'}`, tone: 'good' });
    if (Number.isFinite(interval) && threshold > 0) evidence.push({ label: '判闪间隔', value: `${interval.toFixed(3)} 秒`, compare: { measured: interval, threshold, unit: '秒', higherMeans: '出闪' } });
    timeline(detail, result.status === 'failed' ? 'error' : 'result');
    const historyVisible = round() && (candidateArchive?.isRoundVisible({ runId, round: round() }) ?? true);
    activeSearch = undefined;
    return { runId, round: round(), phase, code, title: labels[code] ?? labels.scriptError, detail, evidence,
      candidateIds: code === 'reverseGuard' && historyVisible && guard ? [guard.id] : [],
      ...(code === 'reverseGuard' && historyVisible && guard?.snapshotId && { candidateRefs: [{ snapshotId: guard.snapshotId,
        rowId: guard.rowId, evidenceId: lastReverse?.evidenceId }] }),
      suggestions: historyVisible ? [{ label: '查看本轮记录', action: { kind: 'openRecord' } }] : [],
      ...(captured && { framePreserved: hasVideo() }), ...(typeof result.inputsStopped === 'boolean' && { inputsStopped: result.inputsStopped }) };
  }
  return { onEvent, report, log, recordSearchBatch, setNextStrategy(strategy) { nextStrategy = strategy; },
    get round() { return round(); }, get phase() { return phase; } };
}

module.exports = { createHuntEvents };
