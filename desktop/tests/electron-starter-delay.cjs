const assert = require('node:assert/strict');

async function testStarterDelay({ evaluate, waitFor, call, reload }) {
  const select = selector => `document.querySelector(${JSON.stringify(selector)})`;
  const button = text => `[...document.querySelectorAll('button')].find(node => node.textContent.trim() === ${JSON.stringify(text)})`;
  const click = async (expression, label) => {
    await waitFor(() => evaluate(`Boolean(${expression} && !${expression}.disabled)`), label);
    await evaluate(`${expression}.click()`);
  };
  const field = async (selector, value, enter = false) => {
    const node = select(selector);
    await waitFor(() => evaluate(`Boolean(${node})`), selector);
    await evaluate(`(() => {
      const el = ${node};
      el.focus();
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(el, ${JSON.stringify(value)});
      el.dispatchEvent(new Event('input', { bubbles: true }));
    })()`);
    if (enter) await evaluate(`${node}.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))`);
  };
  async function choose(name) {
    await click(select('[data-testid="change-species"]'), '更换目标精灵');
    await field('[data-testid="species-search"]', name, true);
    await waitFor(() => evaluate(`${select('[data-testid="target-name"]')}?.textContent.includes(${JSON.stringify(name)})`), name);
  }
  async function delayIs(value) {
    await waitFor(() => evaluate(`${select('[data-testid="delay-btn"] b')}?.textContent === ${JSON.stringify(String(value))}`), `Delay ${value}`);
  }
  async function save(species, delay) {
    await click(button('保存配置'), '保存定点配置');
    const read = await waitFor(async () => {
      const config = await call('hunt.getConfig');
      return config.starterAuto && config.target.species === species && config.starterDelaysBySpecies?.[species]?.base === delay && config;
    }, `已保存的物种 ${species} Delay ${delay}`);
    return read.starterDelaysBySpecies;
  }

  await click(select('[data-nav="hunt"]'), '定点页面');
  await click(select('[data-testid="starter-toggle"] input'), '御三家全自动');
  await delayIs(66);
  await click(select('[data-testid="delay-btn"]'), 'Delay 策略');
  await field('#hunt-base-delay', '74', true);
  await click(button('确定'), '确定 Delay 设置');
  await delayIs(74);
  await save(387, 74);
  await choose('小火焰猴');
  await delayIs(66);
  const profiles = await save(390, 66);
  assert.equal(profiles[387].base, 74);
  await choose('草苗龟');
  await delayIs(74);
  await save(387, 74);
  await reload();
  await click(select('[data-nav="hunt"]'), '重新打开定点页面');
  await delayIs(74);
  await choose('小火焰猴');
  await delayIs(66);
  console.log('PASS 桌面保存与重新加载后，草苗龟 Delay 74、小火焰猴 Delay 66 分别生效');
}

module.exports = { testStarterDelay };
