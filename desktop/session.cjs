const LOG_CAPACITY = 10_000;
const LOG_LEVELS = ['debug', 'info', 'warn', 'error'];

function createSession(version) {
  let sequence = 0;
  let hello = { type: 'hello', sample: false, version };
  let devices = {
    type: 'devices',
    devices: {
      video: { status: 'disconnected' },
      easycon: { status: 'disconnected', busyBy: null },
      ports: [],
      cameras: [],
    },
  };
  const progressByJob = new Map();
  const subscribers = new Set();
  const logs = [];
  let logId = 0;
  const shared = new Map();
  const replayable = new Set(['frame', 'overlay', 'script.state', 'controller.output', 'controller.keyboard', 'capture.progress', 'capture.result', 'capture.live']);
  const taskFields = new Set(['phase', 'progress', 'target.locked', 'capture.progress', 'tid.rows', 'naming.result', 'search.snapshot']);
  let task;

  function retainTask(event) {
    if (event.type === 'run.preparing' || event.type === 'run.started') {
      const preparing = event.type === 'run.preparing';
      if (preparing && task?.start.runId === event.runId) return;
      const preparation = task?.start.runId === event.runId ? task.start : undefined;
      const generation = event.deviceGeneration ?? preparation?.deviceGeneration;
      const start = generation === event.deviceGeneration ? event : { ...event, deviceGeneration: generation };
      task = { start, rounds: new Map(), fields: new Map(), timeline: [], round: preparing ? 0 : 1 };
      return;
    }
    const data = event.summary ?? event.report ?? event.progress ?? event.item ?? event.result ?? event.snapshot ?? event;
    if (!task || (data.runId !== task.start.runId && !(event.type === 'progress.clear' && data.runId === '*'))) return;
    if (event.type === 'round.started' || event.type === 'round.updated') {
      if (event.type === 'round.started') {
        if (data.round < task.round || data.round <= (task.cleared?.throughRound ?? -1)) return;
        if (task.round <= (task.cleared?.throughRound ?? -1)) task.rounds.delete(task.round);
        task.round = data.round;
        task.fields.clear();
        task.timeline = [];
      } else if (!task.rounds.has(data.round)) return;
      task.rounds.set(data.round, { type: 'round.started', summary: data });
      if (task.rounds.size > 100) task.rounds.delete(task.rounds.keys().next().value);
    } else if (event.type === 'run.stopping') {
      task.stopping = event;
    } else if (event.type === 'run.stopped') {
      task.fields.delete('progress');
      task.stopped = event;
    } else if (!task.stopped && (data.round === undefined || data.round === task.round)) {
      if (event.type === 'timeline') {
        task.timeline.push(event);
        if (task.timeline.length > 200) task.timeline.shift();
      } else if (event.type === 'progress.clear') {
        task.fields.delete('progress');
      } else if (event.type === 'target.cleared') {
        const roundState = task.rounds.get(data.round);
        if (roundState && roundState.summary.lockedAdv !== undefined) {
          task.rounds.set(data.round, { ...roundState, summary: { ...roundState.summary, lockedAdv: undefined } });
        }
        task.fields.set('target.locked', { sequence, event });
      } else if (taskFields.has(event.type)) {
        if (event.type === 'phase' && event.phase !== 'capture') task.fields.delete('capture.progress');
        task.fields.set(event.type, { sequence, event });
      }
    }
  }

  function withoutHistoryLinks(event) {
    const { candidateRefs, ...report } = event.report;
    return { ...event, report: { ...report, candidateIds: [],
      suggestions: report.suggestions?.filter(item => item.action.kind !== 'openRecord') ?? [] } };
  }

  function publish(event) {
    if (event.type === 'run.stopped' && task?.start.runId === event.report.runId &&
        event.report.round <= (task.cleared?.throughRound ?? -1)) {
      event = withoutHistoryLinks(event);
    }
    if (event.type === 'log') {
      const entry = { ...event.entry, id: ++logId, ts: event.entry.ts ?? Date.now() };
      logs.push(entry);
      if (logs.length > LOG_CAPACITY) logs.shift();
      event = { type: 'log', entry };
    }
    if (event.type === 'hello') hello = event;
    if (event.type === 'devices' || event.type === 'device.status') {
      const previous = devices.devices.video;
      const next = event.devices.video;
      if (next.status !== 'connected' || previous.sourceId !== next.sourceId) {
        shared.delete('frame');
        shared.delete('overlay');
        shared.delete('capture.live');
      }
      const previousController = devices.devices.easycon;
      const nextController = event.devices.easycon;
      if (nextController.status !== 'connected' || previousController.port !== nextController.port) {
        shared.delete('controller.output');
      }
      devices = { type: 'devices', devices: event.devices };
    }
    if (event.type === 'frame.clear') {
      shared.delete('frame');
      shared.delete('overlay');
    } else if (replayable.has(event.type) && event.runId === undefined) {
      if (event.type === 'capture.progress') shared.delete('capture.result');
      if (event.type === 'capture.result') shared.delete('capture.progress');
      shared.set(event.type, event);
    }
    if (event.type === 'static.progress') {
      if (!progressByJob.has(event.jobId) && progressByJob.size >= 8) {
        progressByJob.delete(progressByJob.keys().next().value);
      }
      progressByJob.set(event.jobId, event);
    }
    if (event.type === 'preflight') shared.set(`preflight:${event.task}`, event);
    if (event.type === 'delay.estimate' || event.type === 'app.activity' || event.type === 'logs.settings') shared.set(event.type, event);
    retainTask(event);
    const message = { sequence: ++sequence, event };
    for (const send of subscribers) send(message);
  }

  function attach(send) {
    subscribers.add(send);
    return () => subscribers.delete(send);
  }

  function snapshot() {
    const events = [hello, devices, ...progressByJob.values()];
    for (const kind of ['controller.output', 'controller.keyboard', 'frame', 'overlay', 'script.state', 'capture.progress', 'capture.result',
      'capture.live', 'preflight:hunt', 'preflight:starter', 'preflight:tid', 'delay.estimate', 'app.activity', 'logs.settings']) {
      const event = shared.get(kind);
      if (event) events.push(event);
    }
    if (task) {
      events.push(task.start, ...task.rounds.values());
      const fields = [...task.fields.values()].sort((a, b) => a.sequence - b.sequence);
      events.push(...fields.map(field => field.event));
      if (task.cleared) events.push(task.cleared);
      events.push(...task.timeline);
      if (task.stopping) events.push(task.stopping);
      if (task.stopped) events.push(task.stopped);
    }
    for (const entry of logs.slice(-100)) events.push({ type: 'log', entry });
    return { sequence, events };
  }

  function clearRecords(runId) {
    const event = { type: 'records.cleared', ...(runId !== undefined && { runId }) };
    if (task?.rounds.size && (runId === undefined || task.start.runId === runId)) {
      event.throughRound = task.round;
      task.cleared = event;
      for (const round of task.rounds.keys()) {
        if (round !== task.round) task.rounds.delete(round);
      }
      task.timeline = [];
      if (task.stopped) {
        task.fields.delete('tid.rows');
        task.stopped = withoutHistoryLinks(task.stopped);
      }
    }
    publish(event);
  }

  function queryLogs({ runId, round, sources, level, minLevel, q, afterId, limit = 100 } = {}) {
    const count = Number.isInteger(limit) ? Math.min(LOG_CAPACITY, Math.max(0, limit)) : 100;
    const search = typeof q === 'string' ? q.toLowerCase() : '';
    const floor = LOG_LEVELS.indexOf(minLevel);
    const selectedSources = Array.isArray(sources) ? new Set(sources) : null;
    if (!count) return [];
    return logs.filter(entry =>
      (!Number.isSafeInteger(afterId) || entry.id > afterId) &&
      (runId === undefined || runId === entry.runId) &&
      (round === undefined || round === entry.round) &&
      (!selectedSources || selectedSources.has(entry.source)) &&
      (level === undefined || entry.level === level) &&
      (floor < 0 || LOG_LEVELS.indexOf(entry.level) >= floor) &&
      (!search || String(entry.text).toLowerCase().includes(search)),
    ).slice(-count);
  }

  function setRuntimeError(error) {
    const runtimeError = error ? String(error.message || error) : undefined;
    if (hello.runtimeError !== runtimeError) publish({ type: 'hello', sample: false, version, runtimeError });
  }

  return { publish, attach, snapshot, setRuntimeError, queryLogs, clearRecords };
}

module.exports = { createSession };
