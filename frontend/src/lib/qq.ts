import type { QqResult } from '../contract/types';

export const qqRecipientLabel = { user: '私聊', group: '群聊' } as const;

export function qqResultText(result: QqResult, success: string, failure: string): string {
  const headline = result.ok ? result.message || success : result.deliveries?.length ? failure : result.error || result.message || failure;
  const details = result.deliveries?.map((delivery) => {
    const outcome = delivery.ok ? delivery.message || '发送成功' : delivery.error || delivery.message || '发送失败';
    return `${qqRecipientLabel[delivery.kind]}：${outcome}`;
  });
  return details?.length ? `${headline.replace(/[。.]$/, '')}。${details.join('；')}` : headline;
}
