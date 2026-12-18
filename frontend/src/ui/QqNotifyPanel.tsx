import { useEffect, useState } from 'react';
import type { QqBinding, QqRecipient, QqSettings, QqSettingsInput } from '../contract/types';
import { errorText } from '../lib/frames';
import { copyText } from '../lib/format';
import { qqBindingCode, qqRecipientLabel, qqResultText } from '../lib/qq';
import { api, setState, setUi, useStore } from '../store';
import { Spinner } from './icons';

const recipientKinds = ['user', 'group'] as const;
const eventLabels = { onCompleted: '出闪或任务完成', onFailed: '异常停机', onStopped: '手动停止', attachImage: '附带图片' } as const;

function updateIndicator(settings: QqSettings) {
  setState((state) => ({ notify: { ...state.notify, qqEnabled: settings.enabled } }));
}

export function QqNotifyPanel({ desktop }: { desktop: boolean }) {
  const [saved, setSaved] = useState<QqSettings | null>(null);
  const [draft, setDraft] = useState<QqSettingsInput | null>(null);
  // 干净模式只遮住显示：AppID 按密码框显示，绑定码换成圆点，复制仍取真实值。
  const record = useStore((s) => s.ui.record);
  const [binding, setBinding] = useState<QqBinding | null>(null);
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState<{ ok: boolean; text: string } | null>(null);
  const [reload, setReload] = useState(0);
  const pendingBinding = binding?.status === 'connecting' || binding?.status === 'waiting';
  const bindingCode = qqBindingCode(binding);
  const dirty = saved !== null && draft !== null && Object.entries(draft).some(([key, value]) => key === 'secret' ? !!value : saved[key as keyof QqSettings] !== value);

  const load = (settings: QqSettings) => {
    setSaved(settings);
    const { appId, rememberSecret, userEnabled, groupEnabled, enabled, onCompleted, onFailed, onStopped, attachImage } = settings;
    setDraft({ appId, rememberSecret, userEnabled, groupEnabled, enabled, onCompleted, onFailed, onStopped, attachImage });
    updateIndicator(settings);
  };

  useEffect(() => {
    let active = true;
    // SPEC-16: 查询状态可能完成落盘，须等它返回再读设置，避免重开面板仍显示未绑定。
    api().request('notify.getQqBinding', {}).then(async (status) => {
      if (!active) return;
      const settings = await api().request('notify.getQqSettings', {});
      if (!active) return;
      load(settings);
      setBinding(status);
    }).catch((error: unknown) => { if (active) setFeedback({ ok: false, text: errorText(error) }); });
    return () => { active = false; };
  }, [reload]);

  const acceptBinding = async (status: QqBinding, isActive = () => true) => {
    // SPEC-16: QQ 回传可能抢先于取消或首次响应；只以网关已落盘的状态刷新接收方。
    const settings = status.status === 'bound' ? await api().request('notify.getQqSettings', {}) : null;
    if (!isActive()) return;
    setBinding(status);
    if (settings) {
      load(settings);
      setFeedback({ ok: true, text: 'QQ 接收方已绑定。' });
    }
  };

  useEffect(() => {
    if (!pendingBinding || busy) return;
    let active = true;
    let timer: number;
    const poll = async () => {
      try {
        const status = await api().request('notify.getQqBinding', {});
        if (!active) return;
        await acceptBinding(status, () => active);
        if (active && (status.status === 'connecting' || status.status === 'waiting')) {
          timer = window.setTimeout(poll, 1000);
        }
      } catch (error) {
        if (!active) return;
        // SPEC-16: 查询失败时旧码可能已经轮换，先隐藏，再按原间隔重试。
        setBinding((previous) => previous && { ...previous, code: undefined });
        setFeedback({ ok: false, text: errorText(error) });
        timer = window.setTimeout(poll, 2000);
      }
    };
    timer = window.setTimeout(poll, 1000);
    return () => { active = false; window.clearTimeout(timer); };
  }, [pendingBinding, busy]);

  const act = async (action: () => Promise<void>) => {
    setBusy(true);
    setFeedback(null);
    try { await action(); }
    catch (error) { setFeedback({ ok: false, text: errorText(error) }); }
    finally { setBusy(false); }
  };
  const set = (patch: Partial<QqSettingsInput>) => {
    setDraft((previous) => previous && { ...previous, ...patch });
    setFeedback(null);
  };
  const startBinding = (kind: QqRecipient) => act(async () => {
    await acceptBinding(await api().request('notify.startQqBinding', { kind }));
  });
  const cancelBinding = () => act(async () => {
    await acceptBinding(await api().request('notify.cancelQqBinding', {}));
  });
  const runTest = (method: 'notify.testQq' | 'notify.verifyQq') => act(async () => {
    const result = await api().request(method, {});
    const sending = method === 'notify.testQq';
    setFeedback({ ok: result.ok, text: qqResultText(result, sending ? 'QQ 测试通知已发送。' : '机器人凭据验证成功。', sending ? 'QQ 测试通知发送失败。' : '凭据验证失败。') });
  });
  const openGuide = () => {
    if (!desktop) return setUi({ modal: 'guide', popover: null });
    void act(async () => {
      const result = await api().request('notify.openQqGuide', {});
      if (!result.ok) throw new Error(result.error || '无法打开 QQ 绑定教程。');
    });
  };

  return <>
    <div className="pop-h">QQ 机器人通知</div>
    <div className="pop-b col" style={{ gap: 10 }} data-testid="qq-notify-panel">
      {draft && saved ? <>
        <label className="chk"><input type="checkbox" checked={draft.enabled} disabled={busy || pendingBinding} onChange={(e) => set({ enabled: e.target.checked })} />启用 QQ 远程通知</label>
        <div className="field"><label htmlFor="qq-app-id">机器人 AppID</label><input className="inp" id="qq-app-id" type={record ? 'password' : 'text'} autoComplete="off" value={draft.appId} onChange={(e) => set({ appId: e.target.value })} disabled={busy || pendingBinding} /></div>
        <div className="field"><label htmlFor="qq-app-secret">机器人 AppSecret</label><input className="inp" id="qq-app-secret" type="password" autoComplete="new-password" value={draft.secret ?? ''} placeholder={saved.hasSecret ? '已设置，留空保留' : '填写机器人密钥'} onChange={(e) => set({ secret: e.target.value })} disabled={busy || pendingBinding} /></div>
        <label className="chk"><input type="checkbox" checked={draft.rememberSecret} disabled={busy || pendingBinding} onChange={(e) => set({ rememberSecret: e.target.checked })} />记住密钥</label>
        <div className="row wrap">
          <button className="btn sm" disabled={busy || pendingBinding || !dirty} onClick={() => void act(async () => {
            const { secret, ...input } = draft;
            const settings = await api().request('notify.saveQqSettings', { ...input, ...(secret?.trim() ? { secret: secret.trim() } : {}) });
            load(settings);
            setFeedback({ ok: true, text: '已保存 QQ 通知配置。' });
          })}>保存 QQ 配置</button>
          <button className="btn sm" disabled={busy || pendingBinding || dirty || !saved.appId || !saved.hasSecret} onClick={() => void runTest('notify.verifyQq')}>验证凭据</button>
          <button className="btn link sm" disabled={busy} onClick={openGuide}>注册与绑定教程</button>
        </div>
        {recipientKinds.map((kind) => {
          const bound = kind === 'user' ? saved.userBound : saved.groupBound;
          const key = kind === 'user' ? 'userEnabled' : 'groupEnabled';
          const label = qqRecipientLabel[kind];
          return <div className="row wrap" key={kind}>
            <label className="chk"><input type="checkbox" checked={draft[key]} disabled={busy || pendingBinding || !bound} onChange={(e) => set({ [key]: e.target.checked })} />接收{label}通知</label>
            <span className="dim" style={{ fontSize: 12 }}>{bound ? '已绑定' : '未绑定'}{kind === 'group' && saved.groupOpenidCount > 0 ? `（附加群 ${saved.groupOpenidCount}）` : ''}</span>
            <span className="sp" />
            <button className="btn sm" disabled={busy || pendingBinding || dirty || !saved.appId || !saved.hasSecret} onClick={() => void startBinding(kind)}>{bound ? '重新绑定' : '绑定'}{label}</button>
          </div>;
        })}
        {pendingBinding && <div className="callout col" role="status">
          {bindingCode ? <>
            <span>{bindingCode.kind === 'group' ? '在目标群中 @ 机器人并发送绑定码。' : '向机器人私聊发送绑定码。'}</span>
            {bindingCode.renewed && <span className="hint">绑定码已更新，请发送当前绑定码。</span>}
            <div className="row wrap"><strong className="mono">{record ? '••••••' : bindingCode.code}</strong><span className="dim">剩余 {bindingCode.remainingSeconds} 秒</span>
              <button className="btn sm" disabled={busy} onClick={() => void act(async () => {
                if (!await copyText(bindingCode.code)) throw new Error('无法复制绑定码，请手动选择复制。');
                setFeedback({ ok: true, text: '已复制绑定码。' });
              })}>复制</button></div>
          </> : <span>{binding.status === 'connecting' ? '正在连接 QQ 机器人…' : '正在读取当前绑定码…'}</span>}
          <button className="btn sm" disabled={busy} onClick={() => void cancelBinding()}>取消绑定</button>
        </div>}
        <div className="row wrap">{Object.entries(eventLabels).map(([key, label]) => {
          const field = key as keyof typeof eventLabels;
          return <label className="chk" key={field}><input type="checkbox" checked={draft[field]} disabled={busy || pendingBinding} onChange={(e) => set({ [field]: e.target.checked })} />{label}</label>;
        })}</div>
        <button className="btn sm" disabled={busy || pendingBinding || dirty || !(saved.userEnabled && saved.userBound || saved.groupEnabled && saved.groupBound)} onClick={() => void runTest('notify.testQq')}>{busy && <Spinner />}发送 QQ 测试</button>
        {dirty && <span className="hint">保存修改后即可验证、绑定或发送测试。</span>}
        {binding?.status === 'failed' && <div className="callout warn" role="alert">{binding.error || 'QQ 绑定失败。'}</div>}
        {binding?.status === 'cancelled' && !feedback && <span className="hint" role="status">已取消 QQ 绑定。</span>}
        {!feedback && saved.lastError && <div className="callout warn" role="alert">{saved.lastError}</div>}
      </> : feedback ? <button className="btn sm" onClick={() => { setFeedback(null); setReload((value) => value + 1); }}>重试加载 QQ 配置</button> : <Spinner />}
      {feedback && <div className={'callout ' + (feedback.ok ? 'good-t' : 'warn')} role={feedback.ok ? 'status' : 'alert'}>{feedback.text}</div>}
    </div>
  </>;
}
