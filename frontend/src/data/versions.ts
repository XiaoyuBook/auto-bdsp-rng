/**
 * 游戏版本：名称、单字标记与图标。存档版本标记、以后接入的火红叶绿与剑盾共用。
 * 图标是 Pokémon HOME 的游戏图标，不入库：本机放在 frontend/public/versions/（已在 .gitignore 中忽略），
 * 透明底 128px。缺图时界面改用单字标记。
 */
export type VersionId = 'BD' | 'SP' | 'FR' | 'LG' | 'SW' | 'SH';

export const VERSIONS: Readonly<Record<VersionId, { name: string; short: string; icon: string }>> = {
  BD: { name: '晶灿钻石', short: '钻', icon: '/versions/bd.png' },
  SP: { name: '明亮珍珠', short: '珠', icon: '/versions/sp.png' },
  FR: { name: '火红', short: '火', icon: '/versions/fr.png' },
  LG: { name: '叶绿', short: '叶', icon: '/versions/lg.png' },
  SW: { name: '剑', short: '剑', icon: '/versions/sw.png' },
  SH: { name: '盾', short: '盾', icon: '/versions/sh.png' },
};
