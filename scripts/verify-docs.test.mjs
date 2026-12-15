// verify-docs 门禁自身的测试。每类检查先用反例证明会失败，再用正例证明不误报。
// 运行：node --test scripts/verify-docs.test.mjs
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { afterEach, describe, test } from 'node:test';
import { anchorLabelState, checkRepository, githubSlug, headingAnchors, listFiles, main, markdownLinks, proseKey, testFunctionState } from './verify-docs.mjs';

const roots = [];
afterEach(() => {
  while (roots.length) rmSync(roots.pop(), { recursive: true, force: true });
});

/** 在临时目录写出文件，返回仓库根和参与检查的文件清单。 */
function fixture(files) {
  const root = mkdtempSync(join(tmpdir(), 'verify-docs-'));
  roots.push(root);
  for (const [path, text] of Object.entries(files)) {
    mkdirSync(join(root, dirname(path)), { recursive: true });
    writeFileSync(join(root, path), text);
  }
  return { root, files: Object.keys(files) };
}

function check(files, options = {}) {
  return checkRepository({ ...fixture(files), ...options });
}

/** 可重放的伪随机数（mulberry32）。失败时断言信息带上种子。 */
function rng(seed) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const SPEC = [
  '# 规格',
  '### `SPEC-01` 一',
  '### `SPEC-02` 二',
  '### 0.2 `SPEC-LOCK`：独占',
  '## 9. 落地追踪总表',
  '| 规格编号 | 摘要 |',
  '| --- | --- |',
  '| `SPEC-01` | 一 |',
  '| `SPEC-02` | 二 |',
  '| `SPEC-LOCK` | 独占 |',
  '',
].join('\n');
const SPEC_SOURCE = '// SPEC-01/02: 两条\nfn a() {}\n// SPEC-LOCK: 独占\n';

describe('标题锚点', () => {
  test('按 GitHub 规则生成中文、代码和间隔号标题的锚点', () => {
    assert.equal(githubSlug('9. 落地追踪总表'), '9-落地追踪总表');
    assert.equal(githubSlug('SPEC-01 轮前缩放检查的触发时机'), 'spec-01-轮前缩放检查的触发时机');
    assert.equal(githubSlug('虚拟手柄 · Windows Tauri 桌面版'), '虚拟手柄--windows-tauri-桌面版');
    assert.equal(githubSlug('X56 自定义过帧脚本的兼容边界'), 'x56-自定义过帧脚本的兼容边界');
  });

  test('重名标题依次加 -1、-2，显式 id 同样可用', () => {
    const anchors = headingAnchors('# 记录\n## 记录\n### 记录\n<a id="r1"></a>\n```\n# 代码里的井号\n```\n');
    assert.deepEqual([...anchors].sort(), ['r1', '记录', '记录-1', '记录-2']);
  });
});

/** 在临时目录建 git 仓库：tracked 加入索引，untracked 只写文件。返回仓库根。 */
function gitFixture(tracked, untracked = {}) {
  const { root } = fixture({ ...tracked, ...untracked });
  const git = (...args) => execFileSync('git', args, { cwd: root, stdio: ['ignore', 'pipe', 'pipe'] });
  git('init', '-q');
  if (Object.keys(tracked).length > 0) git('add', '--', ...Object.keys(tracked));
  return root;
}

describe('参与检查的文件', () => {
  test('反例：12-15 另一台机器的 work/ 有大量未跟踪文件，git 输出超过 1 MiB 后退回遍历，把本机产物当文档报错', () => {
    // 约 1.2 MiB 的文件名，超过 Node 旧默认缓冲区。
    const noise = Object.fromEntries(Array.from({ length: 6000 }, (_, i) => [`work/out/${String(i).padStart(6, '0')}-${'x'.repeat(190)}.txt`, '']));
    const root = gitFixture({ 'docs/a.md': '# A\n' }, { ...noise, 'work/report.md': '[缺失](missing.md)\n' });
    const files = listFiles(root);
    assert.deepEqual(files, ['docs/a.md']);
    assert.deepEqual(checkRepository({ root, files }).errors, []);
  });

  test('git 失败时报错，不静默退回遍历', () => {
    const root = gitFixture({ 'docs/a.md': '# A\n' });
    assert.throws(() => listFiles(root, { maxBuffer: 4 }), /maxBuffer|ENOBUFS/);
  });

  test('属性：结果为已跟踪文件，加上所在目录子树中已有跟踪文件的未忽略新文件', () => {
    const dirs = ['', 'docs', 'docs/sub', 'work', 'work/deep', 'crates/a'];
    for (const seed of [4, 19, 20261215]) {
      const random = rng(seed);
      for (let round = 0; round < 6; round++) {
        const tracked = { '.gitignore': '*.log\n' };
        const untracked = {};
        let n = 0;
        for (const dir of dirs) {
          for (let k = Math.floor(random() * 3); k > 0; k--) {
            const roll = random();
            const ext = roll < 0.15 ? 'log' : 'md';
            const path = `${dir ? `${dir}/` : ''}f${n++}.${ext}`;
            if (ext === 'md' && roll < 0.55) tracked[path] = '# t\n';
            else untracked[path] = '# u\n';
          }
        }
        const root = gitFixture(tracked, untracked);
        const parent = (path) => (path.includes('/') ? path.slice(0, path.lastIndexOf('/')) : '');
        const hasTracked = (dir) => Object.keys(tracked).some((path) => dir === '' || path.startsWith(`${dir}/`));
        const expected = [
          ...Object.keys(tracked),
          ...Object.keys(untracked).filter((path) => !path.endsWith('.log') && hasTracked(parent(path))),
        ].sort();
        assert.deepEqual(listFiles(root).sort(), expected, `seed=${seed} round=${round}`);
      }
    }
  });

  test('没有 .git 的同步副本遍历目录，跳过依赖和本机说明', () => {
    const { root } = fixture({ 'docs/a.md': '# A\n', 'node_modules/x/README.md': '', 'CLAUDE.local.md': '' });
    assert.deepEqual(listFiles(root), ['docs/a.md']);
  });
});

describe('链接解析', () => {
  test('忽略代码围栏和行内代码里的链接写法，保留带反引号标签的链接', () => {
    const links = markdownLinks('[`fn_a`](a.rs#L1) 和 `[x](y.md)`\n```md\n[z](missing.md)\n```\n[说明](b.md "标题")\n');
    assert.deepEqual(links.map((link) => [link.label, link.dest]), [['`fn_a`', 'a.rs#L1'], ['说明', 'b.md']]);
  });
});

describe('链接目标', () => {
  test('反例：12-15 前 test_corpus 指向已删除目录和已搬走的图片', () => {
    const { errors } = check({
      'crates/test_corpus/README.md': '[桌面截图](../../frontend/screenshots) · [洞穴示例](../../frontend/public/sample/frame-cave.jpg)\n',
      'frontend/sample-assets/frame-cave.jpg': 'jpg',
    });
    assert.equal(errors.length, 2);
    assert.match(errors[0], /链接目标不存在：..\/..\/frontend\/screenshots/);
  });

  test('目录、文件和中文锚点都能解析，缺失锚点报错', () => {
    const ok = check({ 'docs/a.md': '[b](b.md#二-章节) [dir](../data/) [自身](#标题)\n# 标题\n', 'docs/b.md': '## 二 章节\n', 'data/x.json': '{}' });
    assert.deepEqual(ok.errors, []);
    const bad = check({ 'docs/a.md': '[b](b.md#不存在)\n', 'docs/b.md': '## 二 章节\n' });
    assert.match(bad.errors[0], /没有锚点 #不存在/);
  });

  test('未检出的子模块跳过且不清理其基线；有文件但没有 .git 的同步副本仍按磁盘核对', () => {
    const modules = '[submodule "x"]\n\tpath = third_party/X\n';
    const key = proseKey('docs/a.md', 'third_party/X/a.py', '说明');
    const skipped = check({ '.gitmodules': modules, 'docs/a.md': '[x](../third_party/X/a.py) [说明](../third_party/X/a.py#L1)\n' }, { baseline: [key] });
    assert.deepEqual(skipped, { errors: [], stale: [], prose: [] });
    const copy = check({ '.gitmodules': modules, 'third_party/X/b.py': 'x = 1\n', 'docs/a.md': '[x](../third_party/X/a.py)\n' });
    assert.equal(copy.errors.length, 1);
    const synced = check({ '.gitmodules': modules, 'third_party/X/a.py': 'x = 1\n', 'docs/a.md': '[说明](../third_party/X/a.py#L1)\n' }, { baseline: [key] });
    assert.deepEqual(synced, { errors: [], stale: [], prose: [key] });
  });
});

describe('行号锚点', () => {
  const source = ['', 'fn helper() {}', '', '#[test]', 'fn keeps_the_window() {', '}', ''].join('\n');

  test('反例：函数名标签偏离定义超过两行即判为漂移', () => {
    const { errors } = check({ 'docs/a.md': '[`keeps_the_window`](../x.rs#L1)\n', 'x.rs': `${'\n'.repeat(10)}${source}` });
    assert.equal(errors.length, 1);
    assert.match(errors[0], /行号已漂移/);
  });

  test('越界行号报错，文件名标签按文字标签处理', () => {
    assert.match(check({ 'docs/a.md': '[`keeps_the_window`](../x.rs#L99)\n', 'x.rs': source }).errors[0], /越界/);
    assert.equal(anchorLabelState('automation.rs', source.split('\n'), 5), 'prose');
    assert.equal(anchorLabelState('`crate::keeps_the_window()`', source.split('\n'), 5), 'verified');
  });

  test('文字标签只允许基线中的存量，基线多出的条目记为失效', () => {
    const files = { 'docs/a.md': '[说明](../x.rs#L2)\n', 'x.rs': source };
    const key = proseKey('docs/a.md', 'x.rs', '说明');
    assert.match(check(files).errors[0], /新增文字标签的行号链接/);
    assert.deepEqual(check(files, { baseline: [key] }), { errors: [], stale: [], prose: [key] });
    assert.deepEqual(check(files, { baseline: [key, key, 'docs/gone.md -> x.rs :: 旧'] }).stale, [key, 'docs/gone.md -> x.rs :: 旧']);
  });

  test('属性：标识符标签通过当且仅当定义与锚点相差不超过两行', () => {
    for (const seed of [1, 7, 20261215]) {
      const random = rng(seed);
      for (let round = 0; round < 60; round++) {
        const before = Math.floor(random() * 30);
        const line = before + 1;
        const offset = Math.floor(random() * 13) - 6;
        const lines = [...Array(before).fill('// 填充'), 'fn target_fn() {}', ...Array(10).fill('// 填充')];
        const anchor = Math.min(Math.max(line + offset, 1), lines.length);
        const expected = Math.abs(anchor - line) <= 2 ? 'verified' : 'drifted';
        assert.equal(anchorLabelState('`target_fn`', lines, anchor), expected, `seed=${seed} round=${round} line=${line} anchor=${anchor}`);
      }
    }
  });

  test('属性：新增违规数等于每个键的链接数超出基线的部分，失效数等于基线超出链接的部分', () => {
    for (const seed of [3, 11, 20261215]) {
      const random = rng(seed);
      for (let round = 0; round < 25; round++) {
        const labels = ['甲', '乙', '丙'];
        const linkCounts = labels.map(() => Math.floor(random() * 3));
        const baselineCounts = labels.map(() => Math.floor(random() * 3));
        const doc = labels.flatMap((label, i) => Array(linkCounts[i]).fill(`[${label}](../x.rs#L1)`)).join('\n');
        const baseline = labels.flatMap((label, i) => Array(baselineCounts[i]).fill(proseKey('docs/a.md', 'x.rs', label)));
        const result = check({ 'docs/a.md': `${doc}\n`, 'x.rs': 'fn x() {}\n' }, { baseline });
        const added = labels.reduce((sum, _, i) => sum + Math.max(0, linkCounts[i] - baselineCounts[i]), 0);
        const stale = labels.reduce((sum, _, i) => sum + Math.max(0, baselineCounts[i] - linkCounts[i]), 0);
        assert.equal(result.errors.length, added, `seed=${seed} round=${round}`);
        assert.equal(result.stale.length, stale, `seed=${seed} round=${round}`);
      }
    }
  });
});

describe('本机专用链接', () => {
  test('反例：12-15 前缺陷登记中的会话链接', () => {
    const { errors } = check({ 'docs/DEFECT_REGISTER.md': '|R|12-14 [六项审查及用户批注](thread://01a2730a-25ca-7592-bd48-985370ef016e?hostId=local) `ee05869`|\n' });
    assert.match(errors[0], /docs\/DEFECT_REGISTER.md:1: 引用了本机专用的会话链接/);
  });

  test('行内代码和代码围栏里提到这种写法不算引用', () => {
    assert.deepEqual(check({ 'docs/a.md': '不要提交 `thread://…?hostId=local`。\n```\nthread://x\n```\n' }).errors, []);
  });

  test('反例：12-15 防御性模式草稿把盘符路径当链接，门禁曾当作网址协议跳过', () => {
    const draft = '[prepared_tid_preserves_damage_during_takeover](D:/codex_project/auto_bdsp_rng/crates/bdsp_core_gateway/tests/hunt_transactions.rs:229)\n';
    const { errors } = check({ 'docs/draft.md': draft });
    assert.equal(errors.length, 1);
    assert.match(errors[0], /^docs\/draft.md:1: 链接指向本机绝对路径/);
  });

  test('属性：盘符、UNC 和 file: 链接都报本机路径，网址和仓库内相对链接不受影响', () => {
    for (const seed of [5, 13, 20261215]) {
      const random = rng(seed);
      const pick = (items) => items[Math.floor(random() * items.length)];
      for (let round = 0; round < 60; round++) {
        const letter = String.fromCharCode(65 + Math.floor(random() * 26));
        const drive = random() < 0.5 ? letter : letter.toLowerCase();
        const slash = pick(['/', '\\']);
        const segments = Array.from({ length: 1 + Math.floor(random() * 3) }, () => pick(['dev', 'codex_project', 'auto-bdsp-rng', 'a.rs']));
        const local = pick([
          `${drive}:${slash}${segments.join(slash)}`,
          `<${drive}:${slash}${segments.join(slash)}>`,
          `\\\\host\\share\\${segments.join('\\')}`,
          `${pick(['file', 'FILE'])}:///${drive}:/${segments.join('/')}`,
        ]);
        const remote = pick(['https://example.com/a', 'http://example.com', 'mailto:x@example.com']);
        const doc = `[本机](${local}) [远端](${remote}) [仓库](b.md)\n`;
        const { errors } = check({ 'docs/a.md': doc, 'docs/b.md': '# b\n' });
        assert.equal(errors.length, 1, `seed=${seed} round=${round} link=${local}`);
        assert.match(errors[0], /链接指向本机绝对路径/, `seed=${seed} round=${round} link=${local}`);
      }
    }
  });
});

describe('SPEC 追踪', () => {
  test('条款、追踪表和源码注释一致时通过，连写形式展开为多个条款', () => {
    assert.deepEqual(check({ 'docs/BEHAVIOR_SPEC.md': SPEC, 'crates/a/src/lib.rs': SPEC_SOURCE }).errors, []);
    const chained = check({ 'docs/BEHAVIOR_SPEC.md': SPEC, 'crates/a/src/lib.rs': '// SPEC-01/SPEC-02/LOCK\n' });
    assert.deepEqual(chained.errors, []);
  });

  test('反例：条款没有源码注释、源码引用不存在的条款、条款不在追踪表', () => {
    const missingComment = check({ 'docs/BEHAVIOR_SPEC.md': SPEC, 'crates/a/src/lib.rs': '// SPEC-01: 一\n// SPEC-LOCK\n' });
    assert.deepEqual(missingComment.errors, ['docs/BEHAVIOR_SPEC.md: SPEC-02 没有任何源码注释或测试引用（AGENTS.md 双重保险）']);
        // 拼接写出笔误条款，避免本文件被门禁当成对不存在条款的引用。
    const typo = ['SPEC', '33'].join('-');
    const unknown = check({ 'docs/BEHAVIOR_SPEC.md': SPEC, 'crates/a/src/lib.rs': `${SPEC_SOURCE}// ${typo}: 笔误\n` });
    assert.equal(unknown.errors[0], `crates/a/src/lib.rs:4: 引用了 docs/BEHAVIOR_SPEC.md 中不存在的条款 ${typo}`);
    const noRow = check({ 'docs/BEHAVIOR_SPEC.md': SPEC.replace('| `SPEC-02` | 二 |\n', ''), 'crates/a/src/lib.rs': SPEC_SOURCE });
    assert.deepEqual(noRow.errors, ['docs/BEHAVIOR_SPEC.md: SPEC-02 不在第 9 节落地追踪总表中']);
  });

  test('脚本中的条款编号要求条款存在，但不算源码注释', () => {
    const { errors } = check({ 'docs/BEHAVIOR_SPEC.md': SPEC, 'scripts/x.ps1': '# SPEC-01/02/LOCK\n' });
    assert.equal(errors.length, 3);
    assert.ok(errors.every((error) => error.includes('没有任何源码注释')));
  });
});

describe('防御性模式', () => {
  const ENTRY = (id, overrides = {}) => {
    const fields = {
      适用: '改配置写入口。',
      防止: '`X07`、`S02`',
      评审时问: '\n- 写入前复核原件吗？',
      验证: '改坏原件后断言逐字节不变。',
      依据: 'R.2、`SPEC-01`',
      现有回归: '[`kept_original`](../../crates/a/tests/t.rs)',
      ...overrides,
    };
    return [`## ${id}：写盘前复核原件`, '', ...Object.entries(fields).map(([name, text]) => `**${name}**：${text}`), ''].join('\n');
  };
  const repo = (pages, readme = Object.keys(pages).map((name) => `[页](${name})`).join(' ')) => ({
    'docs/DEFECT_REGISTER.md': '|编号|说明|\n|---|---|\n|X07|损坏原件|\n|S02|先保存|\n|H|来源|\n',
    'docs/CODING_RULES.md': '# 编码规则\n## R.2：边界解析\n### 原因\n## R.3：一处判定\n',
    'docs/BEHAVIOR_SPEC.md': SPEC,
    'crates/a/src/lib.rs': SPEC_SOURCE,
    'crates/a/tests/t.rs': '#[test]\nfn kept_original() {}\n',
    'docs/defensive-patterns/README.md': `# 防御性模式\n\n${readme}\n\n\`\`\`md\n## 示例：代码块里的标题不算条目\n\`\`\`\n`,
    ...Object.fromEntries(Object.entries(pages).map(([name, text]) => [`docs/defensive-patterns/${name}`, `# 页\n\n${text}`])),
  });

  test('格式齐全、引用存在且已列入路由表时通过', () => {
    // 代码围栏里的标题和字段只是示例，不算条目。
    const example = '```md\n## 示例\n**适用**：x\n```\n';
    assert.deepEqual(check(repo({ 'configuration.md': `${ENTRY('CFG.1')}\n${example}\n${ENTRY('CFG.2')}` })).errors, []);
  });

  test('反例：12-15 另一会话起草的 CFG.1，字段名不符且回归链接为本机盘符路径', () => {
    const draft = [
      '## CFG.1：配置提交时必须重新确认磁盘原件有效',
      '**适用范围**：配置事务。',
      '**防止的缺陷**：`S02`、`X07`',
      '**评审检查**：提交前是否复核原件？',
      '**验证要求**：改坏原件。',
      '**依据**：R.2、R.3、`SPEC-9C`',
      '**现有回归**：[prepared_tid_preserves_damage_during_takeover (line 229)](D:/codex_project/auto_bdsp_rng/crates/bdsp_core_gateway/tests/hunt_transactions.rs:229)',
      '',
    ].join('\n');
    const { errors } = check(repo({ 'configuration.md': draft }));
    assert.equal(errors.length, 2, errors.join('\n'));
    assert.ok(errors.some((error) => /链接指向本机绝对路径/.test(error)));
    assert.ok(errors.some((error) => /CFG.1 的字段应依次为 适用、防止、评审时问、验证、依据、现有回归/.test(error)));
  });

  test('反例：编号重复、前缀不一致、标题不合格式、页面未列入路由表', () => {
    const duplicate = check(repo({ 'a.md': ENTRY('CFG.1'), 'b.md': ENTRY('CFG.1') }));
    assert.equal(duplicate.errors.length, 1);
    assert.match(duplicate.errors[0], /编号 CFG.1 已在 docs\/defensive-patterns\/a.md:3 使用/);
    assert.match(check(repo({ 'a.md': `${ENTRY('CFG.1')}\n${ENTRY('AUT.2')}` })).errors[0], /AUT.2 的前缀与本页首条 CFG 不一致/);
    assert.match(check(repo({ 'a.md': `## 杂项\n\n${ENTRY('CFG.1')}` })).errors[0], /条目标题应为/);
    assert.match(check(repo({ 'a.md': ENTRY('CFG.1') }, '无链接')).errors[0], /路由表没有链接到 docs\/defensive-patterns\/a.md/);
  });

  test('反例：缺陷、规则、条款不存在，回归名不在目标文件中', () => {
    const cases = [
      [{ 防止: '`X99`' }, /不存在的缺陷 X99/],
      [{ 防止: '无' }, /至少引用一个缺陷编号/],
      [{ 防止: '`H`' }, /至少引用一个缺陷编号/],
      [{ 依据: 'R.9' }, /不存在的规则 R.9/],
      // 拼接写出不存在的条款，避免本文件被门禁当成源码引用。
      [{ 依据: `\`${['SPEC', '77'].join('-')}\`` }, /不存在的条款 SPEC.77/],
      [{ 依据: '见上文' }, /至少引用一条编码规则或行为条款/],
      [{ 现有回归: '[`renamed_test`](../../crates/a/tests/t.rs)' }, /回归 renamed_test 不在 crates\/a\/tests\/t.rs 中/],
      [{ 现有回归: '无' }, /至少链接一个测试/],
    ];
    for (const [overrides, expected] of cases) {
      const { errors } = check(repo({ 'a.md': ENTRY('CFG.1', overrides) }));
      assert.equal(errors.length, 1, `${JSON.stringify(overrides)}\n${errors.join('\n')}`);
      assert.match(errors[0], expected);
    }
    // 文件名作文字的链接只核对目标存在，由通用链接检查负责。
    assert.deepEqual(check(repo({ 'a.md': ENTRY('CFG.1', { 现有回归: '[t.rs](../../crates/a/tests/t.rs)' }) })).errors, []);
  });

  test('反例：12-15 独立评审的三处破坏——删光条目、清空评审问题、回归改指使用指南——曾全部通过', () => {
    const empty = check(repo({ 'a.md': '一段说明，没有条目。\n' }));
    assert.equal(empty.errors.length, 1);
    assert.match(empty.errors[0], /^docs\/defensive-patterns\/a.md: 没有任何条目/);
    const noQuestion = check(repo({ 'a.md': ENTRY('CFG.1', { 评审时问: '' }) }));
    assert.equal(noQuestion.errors.length, 1);
    assert.match(noQuestion.errors[0], /CFG.1 的“评审时问”为空/);
    const prose = check(repo({ 'a.md': ENTRY('CFG.1', { 评审时问: '见上文。' }) }));
    assert.match(prose.errors[0], /“评审时问”至少列一个问题/);
    const guide = check({ ...repo({ 'a.md': ENTRY('CFG.1', { 现有回归: '[使用指南](../USAGE.md)' }) }), 'docs/USAGE.md': '# 使用\n' });
    assert.equal(guide.errors.length, 1);
    assert.match(guide.errors[0], /回归 \[使用指南\] 不是测试文件/);
  });

  test('回归必须是测试函数或测试文件：普通函数、外链和空字段都报错', () => {
    const files = { 'crates/a/src/lib.rs': `${SPEC_SOURCE}pub fn helper() {}\n#[cfg(test)]\nmod tests {\n    #[test]\n    #[cfg(windows)]\n    // 说明\n    fn inline_case() {}\n}\n` };
    const run = (regression) => check({ ...repo({ 'a.md': ENTRY('CFG.1', { 现有回归: regression }) }), ...files }).errors;
    assert.deepEqual(run('[`inline_case`](../../crates/a/src/lib.rs)'), []);
    assert.deepEqual(run('[x.test.ts](../../crates/a/tests/t.rs)'), []);
    assert.match(run('[`helper`](../../crates/a/src/lib.rs)')[0], /helper 在 crates\/a\/src\/lib.rs 中不是测试函数/);
    assert.match(run('[`kept_original`](https://example.com/t.rs)')[0], /kept_original 不在 https:\/\/example.com\/t.rs 中/);
    assert.match(run('[说明](https://example.com)')[0], /不是测试文件/);
    assert.match(run('')[0], /“现有回归”为空/);
  });

  test('属性：函数前连续的属性、注释和空行中有测试属性才算测试函数', () => {
    const pieces = [
      ['#[test]', 'attr'],
      ['    #[tokio::test]', 'attr'],
      ['#[cfg(windows)]', 'other'],
      ['    // 说明', 'other'],
      ['', 'other'],
      ['let x = 1;', 'code'],
      ['}', 'code'],
    ];
    for (const seed of [6, 23, 20261215]) {
      const random = rng(seed);
      for (let round = 0; round < 80; round++) {
        const before = Array.from({ length: Math.floor(random() * 6) }, () => pieces[Math.floor(random() * pieces.length)]);
        let expected = 'not-test';
        for (let i = before.length - 1; i >= 0 && before[i][1] !== 'code'; i--) {
          if (before[i][1] === 'attr') expected = 'test';
        }
        const source = [...before.map(([line]) => line), random() < 0.5 ? 'fn target_case() {}' : '    pub async fn target_case() {}', 'fn target_case_two() {}'].join('\n');
        assert.equal(testFunctionState(source, 'target_case'), expected, `seed=${seed} round=${round}\n${source}`);
      }
    }
    assert.equal(testFunctionState('fn other() {}\n', 'target_case'), 'missing');
  });

  test('属性：字段序列恰为六个字段按序时才通过；缺陷违规数等于引用中不存在的编号数', () => {
    const names = ['适用', '防止', '评审时问', '验证', '依据', '现有回归'];
    for (const seed of [2, 17, 20261215]) {
      const random = rng(seed);
      for (let round = 0; round < 40; round++) {
        // 随机删除、重复或交换字段。
        let order = names.filter(() => random() > 0.12);
        if (random() < 0.3 && order.length > 1) {
          const i = Math.floor(random() * (order.length - 1));
          order = [...order.slice(0, i), order[i + 1], order[i], ...order.slice(i + 2)];
        }
        if (random() < 0.15) order.push(order[0] ?? '适用');
        const pool = ['X07', 'S02', 'X99', 'C01a', 'S02'];
        const cited = pool.filter(() => random() < 0.5);
        const missing = cited.filter((id) => !['X07', 'S02'].includes(id)).length;
        const valid = order.join('/') === names.join('/');
        const prevents = cited.map((id) => `\`${id}\``).join('、') || '`X07`';
        const blocks = Object.fromEntries(ENTRY('CFG.1', { 防止: prevents }).split(/\n(?=\*\*)/).slice(1).map((block) => [/^\*\*([^*]+)\*\*/.exec(block)[1], block.trimEnd()]));
        const kept = ['## CFG.1：写盘前复核原件', '', ...order.map((name) => blocks[name]), ''].join('\n');
        const { errors } = check(repo({ 'a.md': kept }));
        const expected = valid ? missing : 1;
        assert.equal(errors.length, expected, `seed=${seed} round=${round} order=${order} cited=${cited}\n${errors.join('\n')}`);
      }
    }
  });
});

describe('决策记录与体积上限', () => {
  test('决策记录的文件名和开头三行', () => {
    const ok = '# 决策：标题\n\n状态：已否决 — 成本过高\n';
    assert.deepEqual(check({ 'docs/decisions/README.md': '# 说明\n', 'docs/decisions/2026-12-15-a-b.md': ok }).errors, []);
    const bad = check({ 'docs/decisions/Plan.md': '# 标题\n状态：完成\n' });
    assert.equal(bad.errors.length, 2);
  });

  test('按 Unicode 码点计数，超过上限或预算中的文件缺失时报错', () => {
    assert.deepEqual(check({ 'AGENTS.md': '规则规则' }, { budgets: { 'AGENTS.md': 4 } }).errors, []);
    assert.match(check({ 'AGENTS.md': '规则规则则' }, { budgets: { 'AGENTS.md': 4 } }).errors[0], /5 字符，超过上限 4/);
    assert.match(check({}, { budgets: { 'docs/X.md': 1 } }).errors[0], /不存在/);
  });
});

describe('命令行', () => {
  test('--prune 只删除失效的基线条目，不新增', () => {
    const live = proseKey('docs/a.md', 'x.rs', '说明');
    const { root } = fixture({
      'docs/a.md': '[说明](../x.rs#L1)\n',
      'x.rs': 'fn x() {}\n',
      'scripts/verify-docs.baseline.json': JSON.stringify({ note: '保留', proseLineAnchors: [live, 'docs/old.md -> x.rs :: 旧'] }),
    });
    const log = console.log;
    console.log = () => {};
    try {
      assert.equal(main(['--prune'], root), 0);
    } finally {
      console.log = log;
    }
    const saved = JSON.parse(readFileSync(join(root, 'scripts/verify-docs.baseline.json'), 'utf8'));
    assert.deepEqual(saved, { note: '保留', proseLineAnchors: [live] });
  });
});
