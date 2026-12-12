import type { Phase } from '../contract/types';

/** 运行阶段的界面文案由前端统一维护，桌面事件和开发场景共用。 */
export const PHASE_LABEL: Record<Phase, string> = {
  idle: '空闲', seedScript: '运行测种脚本', capture: '捕获 Seed', search: '搜索目标', advance: '过帧',
  transition: '过场', correction: '校正', reseed: '补救重测', waitTrigger: '等待触发帧', shiny: '撞闪',
  ocr: 'OCR 判闪', reverse: '自动反查', escape: '逃跑续搜', starterDialog: '御三家对话推进', naming: '取名',
  stopping: '正在停止',
};

export const phaseLabel = (phase: Phase) => PHASE_LABEL[phase];
