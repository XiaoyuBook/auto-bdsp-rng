#!/usr/bin/env node
// 文档门禁：检查仓库内 Markdown 的链接、SPEC 追踪、本机专用引用和常设文档体积。
// 规则见 docs/CODING_RULES.md 的 R.6、R.7，文档分层见 AGENTS.md。只读工作区，
// 发现违规时以退出码 1 结束；`--prune` 只从基线清单中删除已失效的条目，从不新增。
import { execFileSync } from 'node:child_process';
import { existsSync, readdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { dirname, join, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

export const BASELINE_PATH = 'scripts/verify-docs.baseline.json';
export const BUDGETS_PATH = 'scripts/doc-budgets.json';
export const SPEC_PATH = 'docs/BEHAVIOR_SPEC.md';
export const RULES_PATH = 'docs/CODING_RULES.md';
export const DEFECTS_PATH = 'docs/DEFECT_REGISTER.md';
export const PATTERNS_DIR = 'docs/defensive-patterns/';
// 防御性模式条目的六个字段，顺序固定，见 docs/defensive-patterns/README.md。
const PATTERN_FIELDS = ['适用', '防止', '评审时问', '验证', '依据', '现有回归'];
// 测试文件：Rust 的 tests/ 目录、前端 *.test.ts(x)、PowerShell *.Tests.ps1。
const TEST_FILE = /(?:^|\/)tests\/|\.test\.[cm]?[jt]sx?$|\.Tests\.ps1$/;

// 没有 .git 的同步副本退回目录遍历，跳过依赖、产物、子模块和本机说明。
const WALK_SKIP = new Set(['.git', 'node_modules', 'target', 'dist', 'third_party', '.venv', 'build', 'release', 'logs']);
const LOCAL_ONLY_FILES = new Set(['CLAUDE.local.md']);
const SOURCE_DIRS = ['crates/', 'tauri-shell/', 'frontend/src/', 'frontend/scripts/', 'scripts/'];
const SOURCE_EXT = /\.(?:rs|ts|tsx|mjs|js|ps1)$/;
// 只有生产和测试代码中的条款注释才算“源码注释”，门禁脚本自身不计入。
const SPEC_COMMENT_EXT = /\.(?:rs|ts|tsx)$/;
const LOCAL_LINK = /thread:\/\/|[?&]hostId=/;
// 只在本机有效的链接目标：Windows 盘符路径（单字母后跟冒号，没有这样的网址协议）、UNC 共享路径和 file: 地址。
const LOCAL_PATH = /^(?:[a-z]:|\\\\|file:)/i;
// 标识符标签：函数、类型、常量或测试名，可带 `::` 路径。带扩展名的文件名不算标识符。
const IDENTIFIER = /^[A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)*$/;
const LINE_ANCHOR = /^L(\d+)(?:-L?\d+)?$/;
// 行号锚点允许的偏差。标签在目标行上下两行内出现即视为仍指向原处。
const ANCHOR_SLACK = 2;

/**
 * 列出参与检查的仓库相对路径（统一 `/` 分隔）。
 * 有 .git 时取已跟踪文件，以及所在目录已有跟踪文件的未忽略新文件。整个目录都未跟踪的
 * （如本机工作目录、生成产物）由 git 折叠为一项目录并跳过，`git add` 之后才检查。
 * 没有 .git 的同步副本遍历目录。git 失败时直接报错，不退回遍历：遍历会把本机产物当成文档。
 * @param {{maxBuffer?: number}} options maxBuffer 为 git 输出上限（字节），测试用来制造超限。
 */
export function listFiles(root, { maxBuffer = 256 * 1024 * 1024 } = {}) {
  if (!existsSync(join(root, '.git'))) return walk(root, '');
  const out = execFileSync('git', ['-c', 'core.quotepath=false', 'ls-files', '-z', '--cached', '--others', '--exclude-standard', '--directory'], {
    cwd: root,
    encoding: 'utf8',
    maxBuffer,
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  return [...new Set(out.split('\0'))].filter((file) => file && !file.endsWith('/') && !LOCAL_ONLY_FILES.has(file) && existsSync(join(root, file)));
}

function walk(root, prefix) {
  const files = [];
  for (const entry of readdirSync(join(root, prefix), { withFileTypes: true })) {
    if (WALK_SKIP.has(entry.name)) continue;
    const path = prefix ? `${prefix}/${entry.name}` : entry.name;
    if (entry.isDirectory()) files.push(...walk(root, path));
    else if (entry.isFile() && !LOCAL_ONLY_FILES.has(path)) files.push(path);
  }
  return files;
}

/** 按 GitHub（github-slugger）规则把标题文本转换为锚点，不处理重名计数。 */
export function githubSlug(text) {
  return text
    .toLowerCase()
    .replace(/[^\p{L}\p{M}\p{N}\p{Pc} -]/gu, '')
    .replace(/ /g, '-');
}

/** 去掉标题中的行内格式，得到 GitHub 用来生成锚点的纯文本。 */
function headingText(raw) {
  return raw
    .replace(/<[^>]+>/g, '')
    .replace(/!?\[([^\]]*)\]\([^)]*\)/g, '$1')
    .replace(/`([^`]*)`/g, '$1')
    .replace(/(\*\*|__|\*|_|~~)(?=\S)([^]*?\S)\1/g, '$2')
    .trim();
}

/** 返回 Markdown 中可作为链接目标的全部锚点：标题（含重名后缀）与显式 id/name。 */
export function headingAnchors(markdown) {
  const anchors = new Set();
  const seen = new Map();
  for (const { text } of contentLines(markdown)) {
    for (const match of text.matchAll(/<a\s+[^>]*\b(?:id|name)="([^"]+)"/g)) anchors.add(match[1]);
    const heading = /^ {0,3}(#{1,6})\s+(.*?)\s*#*\s*$/.exec(text);
    if (!heading) continue;
    const base = githubSlug(headingText(heading[2]));
    const count = seen.get(base) ?? 0;
    seen.set(base, count + 1);
    anchors.add(count === 0 ? base : `${base}-${count}`);
  }
  return anchors;
}

/** 逐行给出代码围栏之外的正文，行号从 1 开始。 */
function* contentLines(markdown) {
  let fence = null;
  const lines = markdown.split(/\r?\n/);
  for (let i = 0; i < lines.length; i++) {
    const text = lines[i];
    const marker = /^ {0,3}(`{3,}|~{3,})/.exec(text);
    if (marker) {
      if (fence === null) fence = marker[1];
      else if (marker[1][0] === fence[0] && marker[1].length >= fence.length) fence = null;
      continue;
    }
    if (fence === null) yield { line: i + 1, text };
  }
}

/** 行内代码区间，用来排除写在代码里的“链接”。 */
function codeSpans(text) {
  const spans = [];
  const re = /(`+)([^]*?[^`])\1(?!`)/g;
  for (const match of text.matchAll(re)) spans.push([match.index, match.index + match[0].length]);
  return spans;
}

/** 解析行内链接与图片，返回标签、目标和所在行。代码围栏和行内代码里的内容不算链接。 */
export function markdownLinks(markdown) {
  const links = [];
  const re = /!?\[((?:[^[\]]|\[[^\]]*\])*)\]\((<[^>]*>|[^()\s]*(?:\([^()\s]*\)[^()\s]*)*)(?:\s+"[^"]*")?\)/g;
  for (const { line, text } of contentLines(markdown)) {
    const spans = codeSpans(text);
    for (const match of text.matchAll(re)) {
      if (spans.some(([start, end]) => match.index > start && match.index < end)) continue;
      const dest = match[2].replace(/^<|>$/g, '');
      links.push({ line, label: match[1].trim(), dest });
    }
  }
  return links;
}

function decode(value) {
  try {
    return decodeURIComponent(value);
  } catch {
    // 非法百分号编码按原文比较，由“目标不存在”报告。
    return value;
  }
}

/** 行号锚点的标签是否仍指向目标位置：标签原文或其末段标识符出现在目标行附近。 */
export function anchorLabelState(label, targetLines, lineNumber) {
  const plain = label.replace(/`/g, '').replace(/\(\)$/, '').trim();
  const from = Math.max(0, lineNumber - 1 - ANCHOR_SLACK);
  const window = targetLines.slice(from, lineNumber + ANCHOR_SLACK).join('\n');
  if (IDENTIFIER.test(plain)) {
    const name = plain.split('::').pop();
    return new RegExp(`(?<![A-Za-z0-9_])${name}(?![A-Za-z0-9_])`).test(window) ? 'verified' : 'drifted';
  }
  return plain && window.includes(plain) ? 'verified' : 'prose';
}

/** 基线条目的键：所在文档、目标文件和标签，不含会随代码移动的行号。 */
export function proseKey(doc, target, label) {
  return `${doc} -> ${target} :: ${label}`;
}

function readText(root, file, cache) {
  if (!cache.has(file)) cache.set(file, readFileSync(join(root, file), 'utf8'));
  return cache.get(file);
}

/**
 * 检查整个仓库。
 * @param {object} options root 为仓库根目录；files 为参与检查的相对路径；baseline 为已记录的
 *   文字标签行号链接；budgets 为常设文档的字符上限。
 * @returns {{errors: string[], stale: string[], prose: string[]}} errors 为违规；stale 为基线中
 *   已不存在的条目；prose 为当前全部文字标签行号链接的键。
 */
export function checkRepository({ root, files, baseline = [], budgets = {} }) {
  const errors = [];
  const cache = new Map();
  const fileSet = new Set(files);
  const isDir = (path) => existsSync(join(root, path)) && statSync(join(root, path)).isDirectory();
  const markdown = files.filter((file) => file.endsWith('.md'));
  const submodules = submodulePaths(root, cache);
  // 子模块目录为空表示未检出（如 CI 只检出主仓库），其中的链接无法核对。同步副本没有 .git
  // 但有文件，仍按磁盘检查。
  const unchecked = submodules.filter((path) => !isDir(path) || readdirSync(join(root, path)).length === 0);
  const inUnchecked = (target) => unchecked.some((path) => target === path || target.startsWith(`${path}/`));
  const prose = [];

  for (const doc of markdown) {
    const text = readText(root, doc, cache);
    // 行内代码和代码围栏里只是提到这种写法，不算引用。
    for (const { line, text: content } of contentLines(text)) {
      let plain = content;
      for (const [start, end] of codeSpans(content).reverse()) plain = plain.slice(0, start) + plain.slice(end);
      if (LOCAL_LINK.test(plain)) errors.push(`${doc}:${line}: 引用了本机专用的会话链接（thread:// 或 hostId=），其他机器无法打开`);
    }
    for (const { line, label, dest } of markdownLinks(text)) {
      // 盘符的写法与网址协议相同（`D:` 对 `https:`），必须先于协议判断，否则会被当作外链跳过。
      if (LOCAL_PATH.test(dest)) {
        errors.push(`${doc}:${line}: 链接指向本机绝对路径：${dest}。改用仓库内相对路径（R.7）`);
        continue;
      }
      if (/^[a-z][a-z0-9+.-]*:/i.test(dest) || dest.startsWith('//')) continue;
      const hash = dest.indexOf('#');
      const pathPart = decode(hash < 0 ? dest : dest.slice(0, hash));
      const anchor = hash < 0 ? '' : decode(dest.slice(hash + 1));
      const where = `${doc}:${line}`;
      let target = doc;
      if (pathPart) {
        const base = pathPart.startsWith('/') ? root : join(root, dirname(doc));
        const absolute = resolve(base, pathPart.replace(/^\//, ''));
        target = relative(root, absolute).split(sep).join('/');
        const module = submodules.find((path) => target === path || target.startsWith(`${path}/`));
        if (module && inUnchecked(target)) continue;
        const exists = module ? existsSync(absolute) : fileSet.has(target) || isDir(target);
        if (target.startsWith('..') || !exists) {
          errors.push(`${where}: 链接目标不存在：${pathPart}`);
          continue;
        }
      }
      if (!anchor) continue;
      if (target.endsWith('.md')) {
        if (!headingAnchors(readText(root, target, cache)).has(anchor.toLowerCase()) && !headingAnchors(readText(root, target, cache)).has(anchor)) {
          errors.push(`${where}: ${target} 中没有锚点 #${anchor}`);
        }
        continue;
      }
      const lineAnchor = LINE_ANCHOR.exec(anchor);
      if (!lineAnchor || isDir(target)) continue;
      const targetLines = readText(root, target, cache).split(/\r?\n/);
      const lineNumber = Number(lineAnchor[1]);
      if (lineNumber < 1 || lineNumber > targetLines.length) {
        errors.push(`${where}: ${target} 只有 ${targetLines.length} 行，锚点 #${anchor} 越界`);
        continue;
      }
      const state = anchorLabelState(label, targetLines, lineNumber);
      if (state === 'drifted') errors.push(`${where}: [${label}] 不在 ${target}#L${lineNumber} 上下 ${ANCHOR_SLACK} 行内，行号已漂移`);
      else if (state === 'prose') prose.push(proseKey(doc, target, label));
    }
  }

  // 文字标签的行号链接无法自动核对，只允许基线中已有的存量，新增必须用标识符标签。
  const remaining = new Map();
  for (const key of baseline) remaining.set(key, (remaining.get(key) ?? 0) + 1);
  for (const key of prose) {
    const left = remaining.get(key) ?? 0;
    if (left > 0) remaining.set(key, left - 1);
    else errors.push(`新增文字标签的行号链接：${key}。改用函数、类型或测试名作链接文字（R.7）`);
  }
  // 指向未检出子模块的存量条目无法判断是否仍存在，不算失效，避免 --prune 误删。
  const stale = [...remaining]
    .filter(([key]) => !inUnchecked(key.split(' -> ')[1].split(' :: ')[0]))
    .flatMap(([key, count]) => Array(count).fill(key));

  errors.push(...checkSpecTrace(root, files, cache));
  errors.push(...checkDecisions(root, files, cache));
  errors.push(...checkDefensivePatterns(root, files, cache));

  for (const [file, ceiling] of Object.entries(budgets)) {
    if (!fileSet.has(file)) {
      errors.push(`${BUDGETS_PATH}: 预算中的 ${file} 不存在`);
      continue;
    }
    const size = [...readText(root, file, cache)].length;
    if (size > ceiling) errors.push(`${file}: ${size} 字符，超过上限 ${ceiling}。先移走不属于这一层的内容或精简，确需扩容时在同一提交中提高 ${BUDGETS_PATH} 并写明理由`);
  }
  return { errors, stale, prose };
}

/**
 * 决策记录的格式：文件名 `YYYY-MM-DD-主题.md`，首行 `# 决策：标题`，第三行写状态。
 * 状态取“提议”“已实施”或“已否决 — 一句理由”，见 docs/decisions/README.md。
 */
function checkDecisions(root, files, cache) {
  const errors = [];
  for (const file of files) {
    if (!/^docs\/decisions\/[^/]+\.md$/.test(file) || file === 'docs/decisions/README.md') continue;
    const name = file.slice('docs/decisions/'.length);
    if (!/^\d{4}-\d{2}-\d{2}-[a-z0-9-]+\.md$/.test(name)) errors.push(`${file}: 文件名应为 YYYY-MM-DD-小写主题.md`);
    const lines = readText(root, file, cache).split(/\r?\n/);
    if (!/^# 决策：\S/.test(lines[0] ?? '') || lines[1] !== '' || !/^状态：(?:提议|已实施|已否决 — \S.*)$/.test(lines[2] ?? '')) {
      errors.push(`${file}: 开头三行应为“# 决策：标题”、空行、“状态：提议|已实施|已否决 — 理由”`);
    }
  }
  return errors;
}

/**
 * 防御性模式的格式与引用（第一阶段只查格式和引用，是否遵守由评审和测试负责）：
 * 编号全局唯一且同页前缀一致；六个字段齐全且按序；“防止”中的缺陷编号在缺陷登记中存在；
 * “依据”中的 R.n 和 SPEC 条款存在；“现有回归”中以标识符为文字的链接，目标文件里能找到该名字；
 * 每页都列在 README 的路由表中。
 */
function checkDefensivePatterns(root, files, cache) {
  const errors = [];
  const readme = `${PATTERNS_DIR}README.md`;
  const pages = files.filter((file) => file.startsWith(PATTERNS_DIR) && /^[^/]+\.md$/.test(file.slice(PATTERNS_DIR.length)) && file !== readme);
  if (pages.length === 0) return errors;
  const fileSet = new Set(files);
  const defects = new Set();
  if (fileSet.has(DEFECTS_PATH)) {
    for (const match of readText(root, DEFECTS_PATH, cache).matchAll(/^\|([A-Z]+\d[0-9A-Za-z]*)\|/gm)) defects.add(match[1]);
  }
  const rules = new Set();
  if (fileSet.has(RULES_PATH)) {
    for (const match of readText(root, RULES_PATH, cache).matchAll(/^## (R\.\d+)：/gm)) rules.add(match[1]);
  }
  const specs = fileSet.has(SPEC_PATH) ? specClauses(readText(root, SPEC_PATH, cache)).defined : new Set();
  const routed = new Set(
    fileSet.has(readme)
      ? markdownLinks(readText(root, readme, cache)).map(({ dest }) => `${PATTERNS_DIR}${decode(dest.split('#')[0])}`)
      : [],
  );
  const owners = new Map();

  for (const page of pages) {
    if (!routed.has(page)) errors.push(`${readme}: 路由表没有链接到 ${page}`);
    const sections = [];
    for (const { line, text } of contentLines(readText(root, page, cache))) {
      if (/^#{1,2}\s/.test(text)) {
        if (text.startsWith('# ')) {
          sections.push(null);
          continue;
        }
        const heading = /^## ([A-Z]{2,4})\.(\d+)：\S/.exec(text);
        if (!heading) {
          errors.push(`${page}:${line}: 条目标题应为“## 前缀.编号：一句话要求”`);
          sections.push(null);
          continue;
        }
        sections.push({ line, prefix: heading[1], id: `${heading[1]}.${heading[2]}`, fields: [] });
        continue;
      }
      const section = sections.at(-1);
      if (!section) continue;
      const field = /^\*\*([^*]+)\*\*：(.*)$/.exec(text);
      if (field) section.fields.push({ name: field[1], line, text: field[2] });
      else if (section.fields.length > 0) section.fields.at(-1).text += `\n${text}`;
    }
    const patterns = sections.filter(Boolean);
    if (patterns.length === 0) errors.push(`${page}: 没有任何条目。空页面从路由表和目录中删除`);
    for (const pattern of patterns) {
      const where = `${page}:${pattern.line}`;
      if (pattern.prefix !== patterns[0].prefix) errors.push(`${where}: ${pattern.id} 的前缀与本页首条 ${patterns[0].prefix} 不一致`);
      if (owners.has(pattern.id)) errors.push(`${where}: 编号 ${pattern.id} 已在 ${owners.get(pattern.id)} 使用`);
      else owners.set(pattern.id, where);
      const names = pattern.fields.map((field) => field.name);
      if (names.join('/') !== PATTERN_FIELDS.join('/')) {
        errors.push(`${where}: ${pattern.id} 的字段应依次为 ${PATTERN_FIELDS.join('、')}，实际为 ${names.join('、') || '无'}`);
        continue;
      }
      const field = (name) => pattern.fields.find((item) => item.name === name);
      for (const { name, line, text } of pattern.fields) {
        if (!text.trim()) errors.push(`${page}:${line}: ${pattern.id} 的“${name}”为空`);
      }
      const questions = field('评审时问');
      if (questions.text.trim() && !/^\s*- \S/m.test(questions.text)) errors.push(`${page}:${questions.line}: ${pattern.id} 的“评审时问”至少列一个问题（以“- ”开头）`);
      const prevents = field('防止');
      const cited = [...prevents.text.matchAll(/`([A-Z]+\d[0-9A-Za-z]*)`/g)].map((match) => match[1]);
      if (cited.length === 0) errors.push(`${page}:${prevents.line}: ${pattern.id} 的“防止”至少引用一个缺陷编号`);
      for (const id of cited) {
        if (!defects.has(id)) errors.push(`${page}:${prevents.line}: ${pattern.id} 引用了 ${DEFECTS_PATH} 中不存在的缺陷 ${id}`);
      }
      const basis = field('依据');
      const ruleRefs = [...basis.text.matchAll(/\bR\.\d+\b/g)].map((match) => match[0]);
      const specRefs = [...basis.text.matchAll(/\bSPEC-[0-9A-Z]+\b/g)].map((match) => match[0]);
      if (ruleRefs.length + specRefs.length === 0) errors.push(`${page}:${basis.line}: ${pattern.id} 的“依据”至少引用一条编码规则或行为条款`);
      for (const id of ruleRefs) {
        if (!rules.has(id)) errors.push(`${page}:${basis.line}: ${pattern.id} 引用了 ${RULES_PATH} 中不存在的规则 ${id}`);
      }
      for (const id of specRefs) {
        if (!specs.has(id)) errors.push(`${page}:${basis.line}: ${pattern.id} 引用了 ${SPEC_PATH} 中不存在的条款 ${id}`);
      }
      const regression = field('现有回归');
      const links = markdownLinks(regression.text);
      if (links.length === 0) errors.push(`${page}:${regression.line}: ${pattern.id} 的“现有回归”至少链接一个测试`);
      for (const { label, dest } of links) {
        const name = label.replace(/`/g, '').trim();
        const path = decode(dest.split('#')[0]);
        // 本机路径和失效目标由通用链接检查报告。
        if (LOCAL_PATH.test(path)) continue;
        const external = !path || /^[a-z][a-z0-9+.-]*:/i.test(path) || path.startsWith('//');
        const target = external ? '' : relative(root, resolve(root, dirname(page), path)).split(sep).join('/');
        if (!external && !fileSet.has(target)) continue;
        if (!IDENTIFIER.test(name)) {
          // 前端用例名是句子，只能链接到测试文件本身。
          if (external || !TEST_FILE.test(target)) errors.push(`${page}:${regression.line}: ${pattern.id} 的回归 [${name}] 不是测试文件，链接文字用测试函数名或指向测试文件`);
          continue;
        }
        const state = external ? 'missing' : testFunctionState(readText(root, target, cache), name.split('::').pop());
        if (state === 'missing') errors.push(`${page}:${regression.line}: ${pattern.id} 的回归 ${name} 不在 ${target || dest} 中`);
        else if (state === 'not-test') errors.push(`${page}:${regression.line}: ${pattern.id} 的回归 ${name} 在 ${target} 中不是测试函数`);
      }
    }
  }
  return errors;
}

/**
 * 名字在测试源码中的状态：`missing` 找不到 `fn 名字`；`not-test` 找到了但紧邻的属性里没有
 * `#[test]`（含 `#[tokio::test]` 等）；`test` 为测试函数。只看函数前连续的属性、注释和空行。
 */
export function testFunctionState(source, name) {
  const lines = source.split(/\r?\n/);
  const definition = new RegExp(`^\\s*(?:pub(?:\\([^)]*\\))?\\s+)?(?:async\\s+)?fn\\s+${name}\\b`);
  let found = false;
  for (let i = 0; i < lines.length; i++) {
    if (!definition.test(lines[i])) continue;
    found = true;
    for (let j = i - 1; j >= 0 && /^\s*(?:#\[|\/\/|$)/.test(lines[j]); j--) {
      if (/^\s*#\[(?:[\w]+::)*test\b/.test(lines[j])) return 'test';
    }
  }
  return found ? 'not-test' : 'missing';
}

/** `.gitmodules` 中声明的子模块路径。 */
function submodulePaths(root, cache) {
  if (!existsSync(join(root, '.gitmodules'))) return [];
  return [...readText(root, '.gitmodules', cache).matchAll(/^\s*path\s*=\s*(.+?)\s*$/gm)].map((match) => match[1]);
}

/** 行为规格中的条款（`###` 标题里的编号）与第 9 节追踪表的行。 */
function specClauses(spec) {
  const defined = new Set();
  const tableRows = new Set();
  let inTable = false;
  for (const { text } of contentLines(spec)) {
    const heading = /^#{2,6}\s+(.*)$/.exec(text);
    if (heading) {
      inTable = /^9\.\s/.test(heading[1]);
      if (heading[1].startsWith('#')) continue;
      const id = /`(SPEC-[0-9A-Z]+)`/.exec(heading[1]);
      if (id && text.startsWith('###')) defined.add(id[1]);
      continue;
    }
    const row = /^\|\s*`(SPEC-[0-9A-Z]+)`\s*\|/.exec(text);
    if (inTable && row) tableRows.add(row[1]);
  }
  return { defined, tableRows };
}

/** 行为规格条款与源码注释、追踪表互相对应。 */
function checkSpecTrace(root, files, cache) {
  const errors = [];
  if (!files.includes(SPEC_PATH)) return errors;
  const { defined, tableRows } = specClauses(readText(root, SPEC_PATH, cache));
  const commented = new Set();
  for (const file of files) {
    if (!SOURCE_DIRS.some((dir) => file.startsWith(dir)) || !SOURCE_EXT.test(file)) continue;
    const text = readText(root, file, cache);
    text.split(/\r?\n/).forEach((line, index) => {
      // 连写形式 `SPEC-05/09/31` 与 `SPEC-03/SPEC-07` 都展开为各自的条款。
      for (const match of line.matchAll(/\bSPEC-([0-9A-Z]+(?:\/(?:SPEC-)?[0-9A-Z]+)*)/g)) {
        const ids = match[1].split('/').map((id) => `SPEC-${id.replace(/^SPEC-/, '')}`);
        for (const id of ids) {
          if (!defined.has(id)) errors.push(`${file}:${index + 1}: 引用了 ${SPEC_PATH} 中不存在的条款 ${id}`);
          else if (SPEC_COMMENT_EXT.test(file)) commented.add(id);
        }
      }
    });
  }
  for (const id of defined) {
    if (!commented.has(id)) errors.push(`${SPEC_PATH}: ${id} 没有任何源码注释或测试引用（AGENTS.md 双重保险）`);
    if (!tableRows.has(id)) errors.push(`${SPEC_PATH}: ${id} 不在第 9 节落地追踪总表中`);
  }
  for (const id of tableRows) {
    if (!defined.has(id)) errors.push(`${SPEC_PATH}: 追踪表中的 ${id} 没有对应条款`);
  }
  return errors;
}

function loadJson(root, file, fallback) {
  const path = join(root, file);
  return existsSync(path) ? JSON.parse(readFileSync(path, 'utf8')) : fallback;
}

/**
 * 命令行入口。root 默认为本脚本所在仓库，测试可传入临时目录。
 * @returns {number} 进程退出码：0 通过，1 有违规。
 */
export function main(argv, root = resolve(dirname(fileURLToPath(import.meta.url)), '..')) {
  const prune = argv.includes('--prune');
  const baseline = loadJson(root, BASELINE_PATH, { proseLineAnchors: [] });
  const budgets = loadJson(root, BUDGETS_PATH, { ceilings: {} });
  const result = checkRepository({ root, files: listFiles(root), baseline: baseline.proseLineAnchors, budgets: budgets.ceilings });
  if (prune && result.stale.length > 0) {
    const kept = [...baseline.proseLineAnchors];
    for (const key of result.stale) kept.splice(kept.indexOf(key), 1);
    writeFileSync(join(root, BASELINE_PATH), `${JSON.stringify({ ...baseline, proseLineAnchors: kept }, null, 2)}\n`);
    console.log(`已从 ${BASELINE_PATH} 删除 ${result.stale.length} 条失效记录。`);
  } else if (result.stale.length > 0) {
    console.log(`${BASELINE_PATH} 有 ${result.stale.length} 条记录已不存在，运行 node scripts/verify-docs.mjs --prune 清理。`);
  }
  for (const error of result.errors) console.error(error);
  if (result.errors.length > 0) {
    console.error(`文档门禁失败：${result.errors.length} 项。`);
    return 1;
  }
  console.log(`文档门禁通过（${result.prose.length} 个存量文字标签行号链接待改写）。`);
  return 0;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = main(process.argv.slice(2));
}
