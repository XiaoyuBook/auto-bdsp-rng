import type { BackendEvent, Commands } from '../contract/types';
import type { CoreSnapshot, SwitchReport } from '../contract/generated/core-contract';
import { draftUrl, isTauriLiveUrl, normalizeFrame, normalizeVideo } from './preview';
import type { DesktopBridge } from './backend';

type Sequence = string | number;
type Slice = 'devices' | 'controller' | 'activity' | 'capture' | 'script' | 'run' | 'prefs' | 'video' | 'terminal';
type Stream = 'log' | 'timeline' | 'recorded';
type Counters<K extends string> = Partial<Record<K, Sequence>>;

export interface TauriSnapshot {
  sessionEpoch: string;
  watermarks: Counters<Slice>;
  cursors: Counters<Stream>;
  events?: BackendEvent[];
  snapshot?: BackendEvent[] | { events: BackendEvent[] };
}

export interface TauriEvent {
  sessionEpoch: string;
  slice?: Slice;
  sliceSeq?: Sequence;
  seq?: Sequence;
  stream?: Stream;
  cursor?: Sequence;
  /** 日志读取窗口失效时重置，cursor 允许比旧水位更小。 */
  gap?: boolean | 'evicted' | 'ahead' | 'Evicted' | 'Ahead';
  event: BackendEvent;
}

type WireEvent = BackendEvent | TauriEvent;
type Off = () => void | Promise<void>;

export interface TauriRuntime {
  invokeApi: { invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> };
  // 宿主启用了 withGlobalTauri，复用 Tauri v2 的监听、回调及注销协议。
  eventApi?: { listen<T>(event: string, handler: (e: { payload: T }) => void): Promise<Off> };
}

const streamOf = (event: BackendEvent): Stream | undefined => {
  switch (event.type) {
    case 'log':
    case 'log.reset': return 'log';
    case 'timeline': return 'timeline';
    case 'script.recorded': return 'recorded';
    default: return undefined;
  }
};

function counter(value: Sequence | undefined): bigint | undefined {
  if (typeof value === 'number' && Number.isSafeInteger(value) && value >= 0) return BigInt(value);
  if (typeof value === 'string' && /^\d+$/.test(value)) return BigInt(value);
  return undefined;
}

function controllerEvent(report: SwitchReport): BackendEvent {
  const buttons: string[] = report.buttons.map(key => key === 'lStick' ? 'LCLICK' : key === 'rStick' ? 'RCLICK' : key.toUpperCase());
  if (report.hat !== 'center') buttons.push(report.hat.replace(/[A-Z]/g, letter => `_${letter}`).toUpperCase());
  return { type: 'controller.output', buttons, sticks: { LS: report.leftStick, RS: report.rightStick } };
}

function normalizeEvent(event: BackendEvent): BackendEvent {
  switch (event.type) {
    case 'devices':
    case 'device.status': return { ...event, devices: { ...event.devices, video: normalizeVideo(event.devices.video) } };
    case 'frame': return { ...event, frame: normalizeFrame(event.frame, 'frame') };
    default: return event;
  }
}

function describeError(error: unknown): string {
  if (typeof error === 'object' && error && 'message' in error) return String(error.message);
  return String(error);
}

export class TauriBackend implements DesktopBridge {
  constructor(private readonly runtime: TauriRuntime) {}

  private invoke<T>(command: string, payload: object): Promise<T> {
    return this.runtime.invokeApi.invoke('host_request', { command, payload });
  }

  /** 请求失败时保留宿主的错误对象。已带 URL 的响应沿用其地址。 */
  async request<K extends keyof Commands>(command: K, payload: Commands[K]['req']): Promise<Commands[K]['res']> {
    const wire = command === 'controller.setTypingInInput'
      ? { typingInInput: (payload as Commands['controller.setTypingInInput']['req']).typing }
      : payload;
    const response = await this.invoke<Commands[K]['res']>(command, wire);
    switch (command) {
      case 'devices.list': {
        const devices = response as Commands['devices.list']['res'];
        return { ...devices, video: normalizeVideo(devices.video) };
      }
      case 'devices.captureSnapshot': return normalizeFrame(response as Commands['devices.captureSnapshot']['res'], 'pinned');
      case 'config.captureTemplate': {
        const draft = response as Commands['config.captureTemplate']['res'];
        return { ...draft, url: draft.url || draftUrl(draft.draftId) };
      }
      case 'tid.getConfig': {
        const config = response as Commands['tid.getConfig']['res'];
        return { ...config, ocrEnabled: config.ocrEnabled ?? false };
      }
      default: return response;
    }
  }

  async openPreview(): Promise<void> {
    await this.invoke('preview.open', {});
  }

  /** 注册监听后才读取快照。取消时同时封存异步回放与 Tauri 监听。 */
  subscribe(listener: (event: BackendEvent) => void): () => void {
    const eventApi = this.runtime.eventApi;
    if (!eventApi) throw new Error('Tauri 事件接口未加载。');
    let active = true;
    let unlisten: Off | undefined;
    let syncing = true;
    let epoch: string | undefined;
    let watermarks: Counters<Slice> = {};
    let cursors: Counters<Stream> = {};
    let pending: WireEvent[] = [];
    let lastLogGap: string | undefined;
    const retiredEpochs = new Set<string>();
    let liveSource: string | undefined;
    let keyboardRevision = -1;
    const emit = (event: BackendEvent) => {
      if (!active) return;
      if (event.type === 'controller.keyboard' && event.state.revision !== undefined) {
        if (event.state.revision <= keyboardRevision) return;
        keyboardRevision = event.state.revision;
      }
      const normalized = normalizeEvent(event);
      if (normalized.type === 'devices' || normalized.type === 'device.status') {
        const video = normalized.devices.video;
        liveSource = video.status === 'connected' && isTauriLiveUrl(video.previewUrl) ? video.sourceId : undefined;
      } else if (normalized.type === 'sync.reset') {
        liveSource = undefined;
        keyboardRevision = -1;
      } else if (normalized.type === 'frame' && liveSource && normalized.frame.sourceId === liveSource) {
        // 网关通告的是可按键读取的原帧。实时画布由 /live 驱动，避免交替加载两份 JPEG。
        return;
      }
      listener(normalized);
    };
    const closeListener = (off: Off) => { void Promise.resolve().then(off).catch(() => {}); };

    const apply = (wire: WireEvent) => {
      // 键盘状态、浮窗关闭等宿主事件有自己的来源，不参与网关的切片水位。
      if (!('sessionEpoch' in wire)) { emit(wire); return; }
      const { event, slice } = wire;
      const stream = wire.stream ?? streamOf(event);
      const nextCursor = counter(wire.cursor);
      const sliceSeq = counter(wire.sliceSeq ?? wire.seq);
      if (stream) {
        if (stream === 'log' && wire.gap) {
          const gap = `${wire.gap}:${wire.seq ?? wire.sliceSeq ?? wire.cursor ?? ''}`;
          if (gap === lastLogGap) return;
          lastLogGap = gap;
          delete cursors.log;
          if (event.type !== 'log.reset') emit({ type: 'log.reset', entries: [] });
        }
        const previous = counter(cursors[stream]);
        if (nextCursor !== undefined && previous !== undefined && nextCursor <= previous) return;
        if (nextCursor !== undefined) cursors[stream] = nextCursor.toString();
      } else if (slice && sliceSeq !== undefined) {
        const previous = counter(watermarks[slice]);
        if (previous !== undefined && sliceSeq <= previous) return;
        watermarks[slice] = sliceSeq.toString();
      }
      emit(event);
    };

    const fail = (error: unknown) => {
      if (!active) return;
      pending = [];
      syncing = false;
      emit({ type: 'hello', sample: false, version: '', runtimeError: describeError(error) });
    };

    const sync = async (verifyBufferedEpoch = true): Promise<void> => {
      const readSnapshot = () => this.runtime.invokeApi.invoke<TauriSnapshot | CoreSnapshot>('host_snapshot');
      const beforeRead = pending.length;
      let response = await readSnapshot();
      if (!active) return;
      // 旧宿主没有 revision。冲突时至多补读一次，读取之前的旧广播已被新快照覆盖。
      const replay = (value: TauriSnapshot) => value.events ?? (Array.isArray(value.snapshot) ? value.snapshot : value.snapshot?.events);
      const sampled = 'sessionEpoch' in response && replay(response)?.find(e => e.type === 'controller.keyboard')?.state;
      if (sampled && sampled.revision === undefined) {
        const conflict = pending.slice(beforeRead).some(wire => 'type' in wire && wire.type === 'controller.keyboard'
          && (wire.state.enabled !== sampled.enabled || wire.state.available !== sampled.available));
        pending = pending.filter(wire => !('type' in wire && wire.type === 'controller.keyboard'));
        if (conflict) {
          response = await readSnapshot();
          if (!active) return;
        }
      }
      if ('sessionEpoch' in response) {
        const events = replay(response);
        // 会话更换时，先清空未在新快照中出现的旧任务、画面和追加流。
        if (epoch !== response.sessionEpoch) {
          if (!events) throw new Error('宿主快照缺少事件回放。');
          if (epoch !== undefined) {
            retiredEpochs.add(epoch);
            emit({ type: 'sync.reset' });
          }
          epoch = response.sessionEpoch;
          watermarks = { ...response.watermarks };
          cursors = { ...response.cursors };
          lastLogGap = undefined;
          for (const event of events) emit(event);
        } else {
          const keyboard = events?.find(e => e.type === 'controller.keyboard');
          if (keyboard) emit(keyboard);
        }
      } else {
        // 迁移初期的五切片只描述基础资源，没有轮次、日志或预检读模型。
        watermarks = {
          video: response.video.seq, controller: response.controller.seq, run: response.run.seq,
          script: response.script.seq, terminal: response.terminal.seq,
        };
        const info = await this.request('app.getInfo', {});
        if (!active) return;
        emit({ type: 'hello', sample: false, version: info.version });
        const video = response.video.data;
        const devices = await this.request('devices.list', {}).catch(() => undefined);
        if (!active) return;
        if (devices) emit({ type: 'devices', devices });
        else if (video) emit({ type: 'devices', devices: { video: { ...video, status: 'connected' }, easycon: { status: 'disconnected' }, cameras: [], ports: [] } });
        const output = response.controller.data.output;
        if (output) emit(controllerEvent(output));
        const { status, position, error, waitLeftMs } = response.script.data;
        emit({ type: 'script.state', state: { status, line: position?.line, file: position?.file, source: position?.file, waitLeftMs: waitLeftMs ?? undefined,
          error: error ? { message: error, line: position?.line ?? 0, file: position?.file ?? '' } : undefined } });
      }
      const buffered = pending;
      pending = [];
      for (const wire of buffered) {
        if (!('sessionEpoch' in wire) || epoch === wire.sessionEpoch) apply(wire);
        else if (!retiredEpochs.has(wire.sessionEpoch)) pending.push(wire);
      }
      // 若换代恰好发生在第一次快照飞行期间，再核对一次。快照仍未换代则丢弃异代缓冲。
      if (verifyBufferedEpoch && pending.length) return sync(false);
      pending = [];
      syncing = false;
    };

    const receive = ({ payload }: { payload: WireEvent }) => {
      if (!active) return;
      if (syncing) { pending.push(payload); return; }
      if ('sessionEpoch' in payload && payload.sessionEpoch !== epoch) {
        if (retiredEpochs.has(payload.sessionEpoch)) return;
        syncing = true;
        pending.push(payload);
        void sync().catch(fail);
        return;
      }
      apply(payload);
    };

    void eventApi.listen<WireEvent>('backend-event', receive).then(off => {
      if (!active) { closeListener(off); return; }
      unlisten = off;
      return sync();
    }).catch(fail);
    return () => {
      active = false;
      pending = [];
      if (unlisten) closeListener(unlisten);
    };
  }
}
