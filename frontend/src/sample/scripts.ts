import type { ScriptFile } from '../contract/types';

export const SCRIPT_FILES: ScriptFile[] = [
  { path: 'BDSP测种.txt', name: 'BDSP测种.txt', category: 'seed', params: {}, builtin: true },
  { path: 'BDSP地下测种.txt', name: 'BDSP地下测种.txt', category: 'seed', params: {}, builtin: true },
  { path: 'id测种.txt', name: 'id测种.txt', category: 'seed', params: {}, builtin: true },
  { path: 'bdsp过帧.txt', name: 'bdsp过帧.txt', category: 'advance', params: { _目标帧数: 1000 }, builtin: true },
  { path: 'bdsp过帧(优化）.txt', name: 'bdsp过帧(优化）.txt', category: 'advance', params: { _目标帧数: 1000 }, builtin: true },
  // SPEC-05：首行是局部变量，编辑器不显示第二行的参数，执行副本仍能接收注入。
  { path: '神奥图鉴过帧.txt', name: '神奥图鉴过帧.txt', category: 'advance', params: {}, builtin: true },
  { path: '达克莱伊过场.txt', name: '达克莱伊过场.txt', category: 'transition', params: {}, builtin: true },
  { path: '取名.txt', name: '取名.txt', category: 'naming', params: {}, builtin: true },
  { path: '阿尔宙斯.txt', name: '阿尔宙斯.txt', category: 'shiny', params: { _闪帧: 1 }, builtin: true },
  { path: '谢米.txt', name: '谢米.txt', category: 'shiny', params: { _闪帧: 5 }, builtin: true },
  { path: '达克莱伊.txt', name: '达克莱伊.txt', category: 'shiny', params: { _闪帧: 60 }, builtin: true },
  { path: '冥王龙.txt', name: '冥王龙.txt', category: 'shiny', params: { _闪帧: 10 }, builtin: true },
  { path: '玫瑰公园.txt', name: '玫瑰公园.txt', category: 'shiny', params: { _闪帧: 60 }, builtin: true },
  { path: '红圣菇.txt', name: '红圣菇.txt', category: 'shiny', params: { _瞬移精灵槽位: 1 }, builtin: true },
  { path: '美梦神.txt', name: '美梦神.txt', category: 'shiny', params: { _瞬移精灵槽位: 1 }, builtin: true },
  { path: '捕捉反查脚本.txt', name: '捕捉反查脚本.txt', category: 'reverse', params: {}, builtin: true },
  { path: '捕捉反查脚本 游走.txt', name: '捕捉反查脚本 游走.txt', category: 'reverse', params: {}, builtin: true },
  { path: '玫瑰公园捕捉反查脚本.txt', name: '玫瑰公园捕捉反查脚本.txt', category: 'reverse', params: {}, builtin: true },
  { path: '达克莱伊捕捉反查.txt', name: '达克莱伊捕捉反查.txt', category: 'reverse', params: {}, builtin: true },
  { path: '录屏.txt', name: '录屏.txt', category: 'record', params: {}, builtin: true },
  { path: '我的/逃跑.txt', name: '逃跑.txt', category: 'escape', params: {} },
  { path: '我的/按住A连点.txt', name: '按住A连点.txt', category: 'misc', params: { _次数: 30 } },
  { path: 'lib/通用.txt', name: 'lib/通用.txt', category: 'misc', params: {} },
];

export const SCRIPT_TEXT: Record<string, string> = {
  'BDSP测种.txt': `# BDSP 测种：回到可眨眼的站位，等待捕获
# 适用：普通定点（地上）
B
WAIT 600
B
WAIT 600
LS DOWN,300
WAIT 1200
A
WAIT 2000
`,
  '阿尔宙斯.txt': `# 阿尔宙斯 撞闪
# _闪帧：脚本内部等待的帧数，软件在 目标Adv - delay - _闪帧 时启动本脚本
_闪帧 = 1
A
WAIT 120
FOR 3
  A
  WAIT 480
NEXT
WAIT 600
A
`,
  '我的/按住A连点.txt': `# 纯按键示例：无需视频源
_次数 = 30
FOR _次数
  A 80
  WAIT 120
NEXT
PRINT 完成 {_次数} 次
`,
  '取名.txt': `# 取名：在 目标Adv - delay 触发
A
WAIT 800
PLUS
WAIT 400
A
`,
};

export function scriptText(path: string) {
  if (Object.hasOwn(SCRIPT_TEXT, path)) return SCRIPT_TEXT[path];
  // SPEC-02/05：只还原预览所需的随包参数声明，脚本执行仍由桌面后端负责。
  const file = SCRIPT_FILES.find((item) => item.path === path);
  const lines = Object.entries(file?.params ?? {}).map(([key, value]) => `${key} = ${value}`);
  if (path === '神奥图鉴过帧.txt') lines.push('$重置图鉴 = 0', '_目标帧数 = 4000');
  if (file?.category === 'advance') lines.push('$精灵切换开关 = 0');
  return [`# ${path}`, '# 样例数据：脚本内容由后端从 script 目录读取', ...lines, 'A', 'WAIT 500', 'B', 'WAIT 500', ''].join('\n');
}
