import type { QqBinding, QqResult } from '../contract/types';

export const qqRecipientLabel = { user: '私聊', group: '群聊' } as const;

/** SPEC-16: 仅展示监听中且有效的六位码，倒计时沿用网关的剩余整秒。 */
export function qqBindingCode(binding: QqBinding | null) {
  if (binding?.status !== 'waiting' || !binding.kind || !binding.code || !/^\d{6}$/.test(binding.code) || binding.remainingSeconds <= 0) return null;
  return { kind: binding.kind, code: binding.code, remainingSeconds: binding.remainingSeconds, renewed: binding.generation > 1 };
}

export function qqResultText(result: QqResult, success: string, failure: string): string {
  const headline = result.ok ? result.message || success : result.deliveries?.length ? failure : result.error || result.message || failure;
  const details = result.deliveries?.map((delivery) => {
    const outcome = delivery.ok ? delivery.message || '发送成功' : delivery.error || delivery.message || '发送失败';
    return `${qqRecipientLabel[delivery.kind]}：${outcome}`;
  });
  return details?.length ? `${headline.replace(/[。.]$/, '')}。${details.join('；')}` : headline;
}
