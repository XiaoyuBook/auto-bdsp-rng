// The bundled ECS compiler validates every script. This stepper covers the
// control-flow instructions it can pause and resume without replaying input.
const { setImmediate } = require('node:timers/promises');
const { performance } = require('node:perf_hooks');
const path = require('node:path');

const KEYS = new Set('A B X Y L R ZL ZR PLUS MINUS LCLICK RCLICK HOME CAPTURE UP DOWN LEFT RIGHT TOP UP_LEFT UP_RIGHT DOWN_LEFT DOWN_RIGHT UPLEFT UPRIGHT DOWNLEFT DOWNRIGHT TOP_LEFT TOP_RIGHT'.split(' '));
const STICKS = new Map(Object.entries({ RESET: [128, 128], UP: [128, 0], DOWN: [128, 255], LEFT: [0, 128], RIGHT: [255, 128], UPLEFT: [0, 0], UPRIGHT: [255, 0], DOWNLEFT: [0, 255], DOWNRIGHT: [255, 255] }));
const MAX_DURATION = 24 * 60 * 60 * 1000;
const CANCELLED = Symbol('script cancelled');
const ARITHMETIC = ['+', '-', '*', '/', '\\', '%', '&', '|', '^', '<<', '>>'];
const COMPARISON = ['==', '!=', '<', '<=', '>', '>='];

function stickPoint(direction) {
  if (STICKS.has(direction)) return STICKS.get(direction);
  const angle = Number(direction?.integer);
  // The recorder emits degrees in this interval. Leave other numeric forms
  // to the native evaluator, which also supports angles outside one revolution.
  if (!Number.isInteger(angle) || angle < 0 || angle >= 360) return undefined;
  const radians = angle * Math.PI / 180;
  const tangent = Math.tan(radians);
  const cosine = Math.cos(radians);
  const sine = Math.sin(radians);
  const clamp = (value, min, max) => Math.min(max, Math.max(min, value));
  const unit = value => clamp(Number(value.toFixed(4)), -1, 1);
  const y = unit(tangent * Math.sign(cosine));
  const x = tangent === 0 ? Math.sign(cosine) : unit(Math.sign(sine) / tangent);
  const byte = value => Math.trunc(clamp((1 + value) * 128, 0, 255));
  return [byte(x), byte(-y)];
}

function signature(node) {
  return JSON.stringify(node, (key, value) => key === 'location' ? undefined : value);
}

function header(statement) {
  if (statement?.node === 'IfStatement') {
    return { ...statement, branches: statement.branches.map(branch => ({ ...branch, body: [] })), else_body: [] };
  }
  return statement?.body ? { ...statement, body: [] } : statement;
}
function units(program) { return [...program.ast.libraries, program.ast.main]; }
function functions(program) {
  const declarations = new Map();
  for (const unit of units(program)) {
    for (const statement of unit.statements) {
      if (statement.node === 'FunctionDeclaration') declarations.set(statement.name, { statement, unit });
    }
  }
  return declarations;
}
function sourceName(source) {
  if (!source || !path.isAbsolute(source)) return source;
  return `lib/${path.basename(source)}`;
}
function locationInfo(location) {
  return location && { line: location.line, source: sourceName(location.source) };
}

function integer(value) {
  if (typeof value !== 'bigint') throw new Error('此操作需要整数。');
  return value;
}

function duration(value) {
  value = integer(value);
  if (value < 0n || value > MAX_DURATION) throw new Error('时间必须在 0 至 86400000 毫秒之间。');
  return Number(value);
}

function environment(parent, statements, defaults = false) {
  const values = new Map();
  function binding(name) { return values.get(name) || parent?.binding(name); }
  function declare(nodes) {
    for (const s of nodes) {
      if (s.node === 'Assignment' && !binding(s.name)) values.set(s.name, { defaults });
    }
  }
  declare(statements);
  return {
    binding, declare, defaults,
    get(name) {
      const entry = binding(name);
      if (entry?.value !== undefined) return entry.value;
      if (entry?.defaults) return 0n;
      throw new Error(`变量 ${name} 尚未赋值。`);
    },
    assign(name, value, readonly = false) {
      const entry = binding(name);
      if (entry?.readonly) throw new Error(`变量 ${name} 是只读的。`);
      if (entry?.value !== undefined && typeof entry.value !== typeof value) throw new Error(`变量 ${name} 的类型不匹配。`);
      if (entry) Object.assign(entry, { value, readonly });
      else values.set(name, { value, readonly });
    },
    local(name, value, readonly = false) { values.set(name, { value, readonly }); },
  };
}

function canEvaluate(node) {
  switch (node?.node) {
    case 'Literal': return typeof node.value === 'string' || typeof node.value === 'boolean' || typeof node.value?.integer === 'string';
    case 'Name': return ['constant', 'variable'].includes(node.kind);
    case 'Unary': return ['-', '~', 'not'].includes(node.operator) && canEvaluate(node.operand);
    case 'Binary': return [...ARITHMETIC, ...COMPARISON, 'and', 'or'].includes(node.operator) && canEvaluate(node.left) && canEvaluate(node.right);
    default: return false;
  }
}

const int32 = value => BigInt.asIntN(32, value);
const format = value => String(value);
function arithmetic(op, left, right) {
  if (op === '+' && typeof left === 'string' && typeof right === 'string') return left + right;
  if (op === '&' && (typeof left === 'string' || typeof right === 'string')) return format(left) + format(right);
  const a = integer(left), b = integer(right);
  switch (op) {
    case '+': return int32(a + b);
    case '-': return int32(a - b);
    case '*': return int32(a * b);
    case '&': return int32(a & b);
    case '|': return int32(a | b);
    case '^': return int32(a ^ b);
    case '<<': return int32(a << (b & 31n));
    case '>>': return int32(a >> (b & 31n));
    case '/': return int32(a / b);
    case '%': return int32(a - int32(a / b) * b);
    case '\\': {
      const quotient = a / b;
      const remainder = a % b;
      const roundAway = (remainder < 0n ? -remainder : remainder) * 2n >= (b < 0n ? -b : b);
      return int32(roundAway ? quotient + ((a < 0n) === (b < 0n) ? 1n : -1n) : quotient);
    }
    default: throw new Error('此表达式无效。');
  }
}

function compare(op, left, right) {
  if (op === '==') return left === right;
  if (op === '!=') return left !== right;
  if (typeof left !== typeof right || !['string', 'bigint'].includes(typeof left)) throw new Error('比较两侧类型必须相同且支持排序。');
  // UTF-8 ordering follows Unicode scalar order, unlike JavaScript UTF-16 order.
  const order = typeof left === 'string' ? Buffer.compare(Buffer.from(left), Buffer.from(right)) : left < right ? -1 : left > right ? 1 : 0;
  if (op === '<') return order < 0;
  if (op === '<=') return order <= 0;
  if (op === '>') return order > 0;
  return order >= 0;
}

function evaluate(node, scope) {
  if (node.node === 'Literal') return node.value?.integer !== undefined ? int32(BigInt(node.value.integer)) : node.value;
  if (node.node === 'Name') return scope.get(node.name);
  if (node.node === 'Unary') {
    const operand = evaluate(node.operand, scope);
    if (node.operator === 'not') return !operand;
    return int32(node.operator === '-' ? -integer(operand) : ~integer(operand));
  }
  const left = evaluate(node.left, scope);
  if (node.operator === 'and') return Boolean(left) && Boolean(evaluate(node.right, scope));
  if (node.operator === 'or') return Boolean(left) || Boolean(evaluate(node.right, scope));
  const right = evaluate(node.right, scope);
  if (COMPARISON.includes(node.operator)) return compare(node.operator, left, right);
  return arithmetic(node.operator, left, right);
}

function supports(program) {
  if (program.metadata.requires_video) return false;
  const declarations = functions(program);
  const supported = statements => statements.every(s => {
    switch (s.node) {
      case 'Assignment': return !s.indices.length && (s.operator === '=' || ARITHMETIC.includes(s.operator.slice(0, -1))) && canEvaluate(s.expression);
      case 'Wait': return canEvaluate(s.duration);
      case 'ButtonAction': return KEYS.has(s.button) && (!s.duration || canEvaluate(s.duration));
      case 'StickAction': return Boolean(stickPoint(s.direction)) && (!s.duration || canEvaluate(s.duration));
      case 'ForStatement': return [s.count, s.lower, s.upper, s.step].every(part => part === null || canEvaluate(part)) && supported(s.body);
      case 'IfStatement': return s.branches.every(branch => canEvaluate(branch.condition) && supported(branch.body)) && supported(s.else_body);
      case 'WhileStatement': return canEvaluate(s.condition) && supported(s.body);
      case 'BreakStatement': case 'ContinueStatement': case 'ImportStatement': return true;
      case 'FunctionDeclaration': return s.return_type === 'VOID' && s.parameters.every(p => ['INT', 'BOOL', 'STRING', null].includes(p.type_name)) && supported(s.body);
      case 'CallStatement': return (s.name === 'PRINT' || declarations.has(s.name)) && s.arguments.every(canEvaluate);
      default: return false;
    }
  });
  return units(program).every(unit => supported(unit.statements));
}

function forLoop(statement, frame) {
  const scope = environment(frame.scope, [], frame.scope.defaults);
  if (!statement.variable) {
    const limit = statement.count ? integer(evaluate(statement.count, frame.scope)) : null;
    return { limit, scope, next: iteration => limit === null || iteration <= limit };
  }
  const lower = integer(evaluate(statement.lower, frame.scope));
  const upper = integer(evaluate(statement.upper, frame.scope));
  const step = integer(evaluate(statement.step, frame.scope));
  if (!step) throw new Error('FOR 步长不能为 0。');
  const ordered = step > 0n ? lower <= upper : lower >= upper;
  const limit = ordered ? (upper - lower) / step + 1n : 0n;
  const binding = frame.scope.binding(statement.variable);
  if (binding) frame.scope.assign(statement.variable, lower);
  else scope.local(statement.variable, lower, true);
  let current = lower;
  return { limit, scope, next(iteration) {
    if (iteration > 1n) current = int32(current + step);
    if (step > 0n ? current > upper : current < upper) return false;
    scope.binding(statement.variable).value = current;
    return true;
  } };
}

function createStepper(program, { controller, acquire, release, interruptSequence, progress, log, pauseReached }) {
  let currentProgram = program;
  let declarations = functions(program);
  const globals = new Map();
  const library = environment(null, [], true);
  const frames = units(program).map(unit => {
    const scope = unit.library ? library : environment(null, [], true);
    scope.declare(unit.statements);
    globals.set(unit.source, scope);
    return { statements: unit.statements, next: 0, scope };
  }).reverse();
  const called = new Set();
  const consumed = new WeakMap();
  const heldButtons = new Set();
  const heldSticks = new Map();
  let cancelled = false;
  let pauseRequested = false;
  let interrupt;
  let continueRun;
  let location;
  let owner;
  let sequenceActive = false;

  function stop() {
    cancelled = true;
    interrupt?.();
    continueRun?.();
    if (sequenceActive) interruptSequence();
  }

  function check() { if (cancelled) throw CANCELLED; }

  function trace(frame, index, action, waitLeftMs) {
    const loop = frames.findLast(item => item.loop);
    const caller = frames.findLast(item => item.call)?.call;
    const loopLine = loop?.parent.statements[loop.index].location.line;
    return {
      ...locationInfo(frame?.statements[index]?.location),
      action, waitLeftMs,
      loop: loop?.loop.limit && loop.loop.limit <= BigInt(Number.MAX_SAFE_INTEGER) ? { i: Number(loop.iteration), n: Number(loop.loop.limit), line: loopLine } : undefined,
      caller: caller && locationInfo(caller.frame.statements[caller.index].location),
    };
  }

  async function restartInputs() {
    for (const key of heldButtons) { check(); await keyAction(key, true); }
    for (const [side, point] of heldSticks) { check(); await stickAction(side, point); }
  }

  async function checkpoint(frame, index, action = '即将执行', waitLeftMs) {
    check();
    while (pauseRequested) {
      await controller.call('controller.reset', { owner });
      check();
      const gate = new Promise(resolve => { continueRun = resolve; });
      pauseReached(trace(frame, index, action, waitLeftMs));
      await gate;
      continueRun = null;
      check();
      await restartInputs();
    }
  }

  async function wait(frame, index, milliseconds) {
    let remaining = milliseconds;
    do {
      await checkpoint(frame, index, '等待', remaining);
      progress(trace(frame, index, '等待', remaining));
      if (!remaining) break;
      const started = performance.now();
      await new Promise(resolve => {
        const timer = setTimeout(resolve, remaining);
        interrupt = () => { clearTimeout(timer); resolve(); };
      });
      interrupt = null;
      remaining = Math.max(0, Math.ceil(remaining - (performance.now() - started)));
      check();
      if (!pauseRequested) break;
    } while (true);
  }

  async function keyAction(key, down) {
    await controller.call('controller.key', { owner, key, down });
    if (down) heldButtons.add(key);
    else heldButtons.delete(key);
  }

  async function stickAction(side, point) {
    const [x, y] = point;
    await controller.call('controller.stick', { owner, side, x, y });
    if (x === 128 && y === 128) heldSticks.delete(side);
    else heldSticks.set(side, point);
  }

  async function sequence(actions) {
    sequenceActive = true;
    try { await controller.sequence({ owner, actions }); }
    finally { sequenceActive = false; }
  }

  async function executeStatement(s, frame, index) {
    const value = expr => evaluate(expr, frame.scope);
    switch (s.node) {
      case 'FunctionDeclaration': case 'ImportStatement': return;
      case 'Assignment': {
        progress(trace(frame, index, `设置 ${s.name}`));
        const result = value(s.expression);
        frame.scope.assign(s.name, s.operator === '=' ? result : arithmetic(s.operator.slice(0, -1), frame.scope.get(s.name), result), s.constant);
        return;
      }
      case 'Wait': return wait(frame, index, duration(value(s.duration)));
      case 'ButtonAction': {
        progress(trace(frame, index, `${s.button} ${s.action === 'up' ? '松开' : '按下'}`));
        if (s.action !== 'click') return keyAction(s.button, s.action === 'down');
        const ms = duration(value(s.duration));
        await sequence([
          { kind: 'button', key: s.button, down: true }, { kind: 'wait', duration_ms: ms }, { kind: 'button', key: s.button, down: false },
        ]);
        heldButtons.delete(s.button);
        return;
      }
      case 'StickAction': {
        progress(trace(frame, index, `${s.side} ${s.direction}`));
        const side = s.side.startsWith('L') ? 'LS' : 'RS';
        const point = stickPoint(s.direction);
        if (!s.duration) return stickAction(side, point);
        const ms = duration(value(s.duration));
        await sequence([
          { kind: 'stick', side, x: point[0], y: point[1] }, { kind: 'wait', duration_ms: ms }, { kind: 'stick', side, x: 128, y: 128 },
        ]);
        heldSticks.delete(side);
        return;
      }
      case 'IfStatement': {
        const selected = s.branches.find(branch => value(branch.condition));
        const statements = selected?.body ?? s.else_body;
        if (statements.length) frames.push({ statements, next: 0, scope: environment(frame.scope, statements, frame.scope.defaults) });
        return;
      }
      case 'WhileStatement': {
        const loop = { limit: null, next: () => Boolean(value(frame.statements[index].condition)) };
        if (loop.next()) {
          frame.scope.declare(s.body);
          frames.push({ statements: s.body, next: 0, scope: frame.scope, loop, parent: frame, index, iteration: 1n });
        }
        return;
      }
      case 'BreakStatement': case 'ContinueStatement': {
        let level = s.node === 'BreakStatement' ? s.level : 1;
        for (let i = frames.length - 1; i >= 0; i--) {
          if (frames[i].call) break;
          if (!frames[i].loop || --level !== 0) continue;
          if (s.node === 'ContinueStatement') {
            frames.length = i + 1;
            frames[i].next = frames[i].statements.length;
          } else frames.length = i;
          return;
        }
        throw new Error('循环控制语句不在有效的循环内。');
      }
      case 'ForStatement': {
        const loop = forLoop(s, frame);
        if ((loop.limit === null || loop.limit > 0n) && loop.next(1n)) {
          loop.scope.declare(s.body);
          frames.push({ statements: s.body, next: 0, scope: loop.scope, loop, parent: frame, index, iteration: 1n });
        }
        return;
      }
      case 'CallStatement': {
        const args = s.arguments.map(value);
        const found = declarations.get(s.name);
        if (!found) { log(format(args[0] ?? '').replace(/\\$/, '')); return; }
        const { statement: declaration, unit } = found;
        if (frames.length >= 256 + globals.size) throw new Error('脚本调用层级超过限制。');
        const scope = environment(globals.get(unit.source), []);
        declaration.parameters.forEach((parameter, i) => scope.local(parameter.name, parameter.type_name === 'STRING' ? format(args[i]) : args[i]));
        scope.declare(declaration.body);
        called.add(declaration.name);
        frames.push({ statements: declaration.body, next: 0, scope, call: { frame, index } });
      }
    }
  }

  async function execute() {
    try {
      owner = await acquire();
      let steps = 0;
      while (frames.length) {
        if (++steps % 32 === 0) await setImmediate();
        check();
        const frame = frames.at(-1);
        if (frame.next === frame.statements.length) {
          if (frame.loop && !frame.statements.length) {
            await checkpoint(frame.parent, frame.index);
            if (frame.statements.length) continue;
          }
          if (frame.loop?.next(frame.iteration + 1n)) {
            frame.iteration++;
            frame.next = 0;
          } else frames.pop();
          continue;
        }
        await checkpoint(frame, frame.next);
        if (frame.next === frame.statements.length) continue;
        const index = frame.next++;
        const statement = frame.statements[index];
        consumed.set(frame.statements, Math.max(frame.next, consumed.get(frame.statements) || 0));
        location = statement.location;
        await executeStatement(statement, frame, index);
      }
    } catch (error) {
      if (error !== CANCELLED && location) {
        const info = locationInfo(location);
        error.line ??= info.line;
        error.source ??= info.source;
      }
      throw error;
    } finally { if (owner) await release(owner); }
  }

  function replace(program) {
    const updates = new Map();
    function merge(before, after) {
      if (updates.has(before)) return;
      const count = consumed.get(before) || 0;
      if (after.length < count) throw new Error('不能删除已执行的语句。');
      updates.set(before, after);
      for (let index = 0; index < count; index++) {
        const old = before[index];
        const next = after[index];
        if (signature(header(old)) !== signature(header(next))) throw new Error('请只修改尚未执行的语句。');
        if (old.body) merge(old.body, next.body);
        if (old.node === 'IfStatement') {
          old.branches.forEach((branch, i) => merge(branch.body, next.branches[i].body));
          merge(old.else_body, next.else_body);
        }
      }
    }

    const beforeUnits = units(currentProgram);
    const afterUnits = units(program);
    if (beforeUnits.length !== afterUnits.length || beforeUnits.some((unit, i) => unit.source !== afterUnits[i].source)) {
      throw new Error('暂停时不能更换脚本库。');
    }
    beforeUnits.forEach((unit, i) => merge(unit.statements, afterUnits[i].statements));
    const nextFunctions = functions(program);
    for (const name of called) {
      const before = declarations.get(name);
      const after = nextFunctions.get(name);
      if (before.unit.source !== after?.unit.source || signature(header(before.statement)) !== signature(header(after.statement))) {
        throw new Error('请保留已调用函数的声明。');
      }
      merge(before.statement.body, after.statement.body);
    }
    const active = frames.map(frame => {
      const next = updates.get(frame.statements);
      if (!next) throw new Error('无法定位暂停中的语句。');
      return { frame, next };
    });
    for (const { frame, next } of active) {
      frame.scope.declare(next);
      frame.statements = next;
    }
    for (const [before, after] of updates) consumed.set(after, consumed.get(before) || 0);
    currentProgram = program;
    declarations = nextFunctions;
  }

  return {
    execute, stop, replace,
    pause: () => { pauseRequested = true; interrupt?.(); },
    resume: () => { pauseRequested = false; continueRun?.(); },
  };
}

module.exports = { createStepper, supports, KEYS, CANCELLED };
