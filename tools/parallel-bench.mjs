// 用普通 Release 的本地控制接口驱动隐藏窗口。模型、工具和历史都使用夹具。
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { createServer } from 'node:http';
import { mkdir, readFile, readdir, rename, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { monitorEventLoopDelay } from 'node:perf_hooks';
import { setTimeout as delay } from 'node:timers/promises';

const root = path.resolve(import.meta.dirname, '..');
const args = new Map(process.argv.slice(2).map(arg => {
  const split = arg.indexOf('=');
  assert(arg.startsWith('--') && split > 2, `用 --名称=值 传参：${arg}`);
  return [arg.slice(2, split), arg.slice(split + 1)];
}));
const supported = ['exe', 'out', 'sessions', 'children', 'cold', 'rounds', 'chunks', 'interval-ms',
  'faults', 'trace', 'input', 'event-budget-ms'];
for (const key of args.keys()) assert(supported.includes(key), `未知参数：${key}`);
assert.equal(process.platform, 'win32', '需要 Windows 控制接口和进程采样器');
function integer(value, min, max) {
  const n = Number(value);
  assert(Number.isInteger(n) && n >= min && n <= max, `${value} 超出 ${min}–${max}`);
  return n;
}
const exe = path.resolve(args.get('exe') ?? 'D:/t3/release/claudesktop.exe');
const sessionCounts = (args.get('sessions') ?? '1,4,12').split(',').map(n => integer(n, 1, 24));
assert.equal(new Set(sessionCounts).size, sessionCounts.length, '会话数重复');
const children = integer(args.get('children') ?? 4, 0, 4);
const coldCount = integer(args.get('cold') ?? 200, 0, 2000);
const rounds = integer(args.get('rounds') ?? 3, 1, 10);
const chunks = integer(args.get('chunks') ?? 72, 2, 400);
const intervalMs = integer(args.get('interval-ms') ?? 12, 1, 200);
const faults = integer(args.get('faults') ?? 0, 0, 1) === 1;
const trace = integer(args.get('trace') ?? 0, 0, 1) === 1;
const input = integer(args.get('input') ?? 0, 0, 1) === 1;
const eventBudget = args.has('event-budget-ms') ? integer(args.get('event-budget-ms'), 0, 16) : null;
assert(trace || (!input && eventBudget === null), '--input 与 --event-budget-ms 需要 --trace=1');
const typingCount = 44;
const typingIntervalMs = 65;
const benchRoot = path.join(root, '.claudesktop', 'bench');
const output = path.resolve(args.get('out') ?? path.join(benchRoot, `parallel-${Date.now()}`));
assert(output.startsWith(benchRoot + path.sep), '输出须位于 .claudesktop/bench 下');
await mkdir(path.dirname(output), { recursive: true });
await mkdir(output);
const sha256 = createHash('sha256').update(await readFile(exe)).digest('hex');
const config = { exe, sha256, sessionCounts, children, coldCount, rounds, chunks, intervalMs, faults,
  trace, input, eventBudget, typingCount, typingIntervalMs };
const model = 'local-parallel-bench';
const mcpTool = 'mcp__fixture__echo';
const tagPattern = /parallel-bench:(warm|parent|child|cancel):(\d+):(\d+)/g;
const readMarker = 'isolated-parallel-fixture';
const paragraph = index => `Paragraph ${index}. **Isolated parallel benchmark** with a paced local response.\n\n`;
const textOf = content => typeof content === 'string' ? content
  : (content ?? []).filter(block => block.type === 'text').map(block => block.text).join('\n');
const event = (type, data) => ({ t: 'event', event: { type, data } });

function distribution(values) {
  if (!values.length) return null;
  const sorted = values.toSorted((a, b) => a - b);
  const at = p => sorted[Math.ceil(p * sorted.length) - 1];
  return { n: sorted.length, p50: at(0.50), p95: at(0.95), max: sorted.at(-1) };
}

function streamBlock(res, id, type, blocks) {
  res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' });
  const send = value => res.write(`event: ${value.type}\ndata: ${JSON.stringify(value)}\n\n`);
  send({ type: 'message_start', message: { id: `parallel-${id}`, role: 'assistant', usage: { input_tokens: 800, output_tokens: 0 } } });
  for (const [index, block] of blocks.entries()) {
    const { input, ...meta } = block;
    send({ type: 'content_block_start', index, content_block: input ? { ...meta, input: {} } : meta });
    if (input) send({ type: 'content_block_delta', index, delta: { type: 'input_json_delta', partial_json: JSON.stringify(input) } });
    if (type !== 'stream') send({ type: 'content_block_stop', index });
  }
  return {
    text: text => send({ type: 'content_block_delta', index: 0, delta: { type: 'text_delta', text } }),
    end: () => {
      if (type === 'stream') send({ type: 'content_block_stop', index: 0 });
      send({ type: 'message_delta', delta: { stop_reason: type === 'tools' ? 'tool_use' : 'end_turn' }, usage: { output_tokens: 100 } });
      send({ type: 'message_stop' });
      res.end();
    },
  };
}

function provider(requests, errors) {
  const rateLimited = new Set();
  return createServer(async (req, res) => {
    if (req.method === 'GET') return res.end('{"data":[]}');
    const arrived = Date.now();
    const arrivalTick = performance.now();
    try {
      assert.equal(req.url, '/v1/messages');
      const buffers = [];
      for await (const buffer of req) buffers.push(buffer);
      const request = Buffer.concat(buffers);
      const body = JSON.parse(request);
      assert.equal(body.model, model);
      const messages = body.messages ?? [];
      const users = messages.map(message => message.role === 'user' ? textOf(message.content) : '');
      const title = users.some(text => text.startsWith('为下面的对话起一个简短的标题'));
      const userIndex = users.findLastIndex(text => [...text.matchAll(tagPattern)].length > 0);
      const tag = [...(users[userIndex] ?? '').matchAll(tagPattern)].at(-1);
      assert(title || tag, '模拟端点收到未知场景');
      const [, kind, parent, child] = tag ?? [];
      const record = { arrived, arrivalTick, ready: Date.now(), kind: title ? 'title' : kind, parent, child, bytes: request.length };
      const id = requests.push(record);
      if (faults && record.kind === 'parent' && !rateLimited.has(parent)) {
        rateLimited.add(parent);
        record.status = 429;
        res.writeHead(429, { 'content-type': 'application/json', 'retry-after': '1' });
        res.end('{"error":{"message":"parallel benchmark rate limit"}}');
        record.finished = Date.now();
        record.finishTick = performance.now();
        return;
      }
      record.status = 200;
      const tail = messages.slice(userIndex + 1).flatMap(message => Array.isArray(message.content) ? message.content : []);
      const called = new Set(tail.filter(block => block.type === 'tool_use').map(block => block.name));
      const results = tail.filter(block => block.type === 'tool_result');
      const failed = results.find(block => block.is_error);
      if (failed) throw new Error(`${tag?.[0]}：工具失败 ${JSON.stringify(failed).slice(0, 400)}`);
      const available = new Set((body.tools ?? []).map(tool => tool.name));
      let callNumber = 0;
      const tool = (name, input) => {
        assert(available.has(name), `模型未收到 ${name} 的工具定义`);
        return { type: 'tool_use', id: `call-${id}-${++callNumber}`, name, input };
      };
      const search = query => [tool('tool_search', { query })];
      const read = () => tool('read_file', { path: 'fixture.txt', limit: 2 });
      const echo = () => tool(mcpTool, { text: `mcp-marker-${parent}` });
      let blocks;
      if (title) blocks = [{ type: 'text', text: 'Parallel benchmark' }];
      else if (kind === 'warm') {
        if (!available.has(mcpTool) && !called.has('tool_search')) blocks = search(mcpTool);
        else if (!called.has(mcpTool)) blocks = [echo()];
      } else if (kind === 'cancel') {
        res.once('close', () => {
          if (!res.writableEnded) record.disconnected = Date.now();
        });
      } else if (kind === 'child') {
        if (!called.has('read_file')) blocks = [read(), read()];
        else assert(JSON.stringify(results).includes(readMarker), `子会话读盘结果错误：${tag[0]}`);
      } else if (children && !available.has('task')) blocks = search('task');
      else if (!available.has(mcpTool)) blocks = search(mcpTool);
      else if (!called.has('read_file')) {
        blocks = Array.from({ length: children }, (_, index) => tool('task', {
          description: 'Read isolated benchmark fixture',
          subagent_type: 'explore',
          prompt: `parallel-bench:child:${parent}:${index + 1} Read the fixture and report.`,
          wait: false,
        }));
        while (blocks.length < 8) blocks.push(read());
      } else if (!called.has(mcpTool)) {
        assert(JSON.stringify(results).includes(readMarker), `主会话读盘结果错误：${tag[0]}`);
        blocks = [echo(), tool('shell', { command: `echo shell-marker-${parent}`, timeout_secs: 5 })];
      } else if (children && !called.has('task_wait')) {
        blocks = available.has('task_wait') ? [tool('task_wait', { timeout_secs: 25 })] : search('task_wait');
      } else {
        const serialized = JSON.stringify(results);
        assert(serialized.includes(`echo: mcp-marker-${parent}`), 'MCP 回显未回到主会话');
        assert(serialized.includes(`shell-marker-${parent}`), 'shell 回显未回到主会话');
        const reports = serialized + users.slice(userIndex + 1).join('\n');
        const allReady = Array.from({ length: children }, (_, i) => `child-${parent}-${i + 1}-done`)
          .every(marker => reports.includes(marker));
        if (!allReady) blocks = []; // 本轮处理一批报告，余下的由内核续办。
      }

      if (!blocks) {
        const stream = streamBlock(res, id, 'stream', [{ type: 'text', text: '' }]);
        record.first = Date.now();
        record.final = true;
        if (kind === 'warm') {
          assert(JSON.stringify(results).includes('echo: mcp-marker-0'), '预热没有执行 MCP');
          stream.text('warm-done');
        }
        else {
          if (kind === 'child') stream.text(`child-${parent}-${child}-done\n\n`);
          const count = kind === 'cancel' ? Math.max(200, chunks) : chunks;
          for (let i = 0; i < count; i++) {
            if (res.destroyed) return;
            stream.text(paragraph(i + 1));
            await delay(intervalMs);
          }
          if (kind === 'parent') stream.text(`parent-${parent}-done`);
        }
        record.finished = Date.now();
        stream.end();
      } else {
        record.first = Date.now();
        streamBlock(res, id, title ? 'title' : 'tools', blocks).end();
        record.finished = Date.now();
      }
      record.finishTick = performance.now();
    } catch (error) {
      errors.push(error.message);
      if (!res.headersSent) res.writeHead(500, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ error: { message: error.message } }));
    }
  });
}

async function json(file) {
  return JSON.parse(await readFile(file, 'utf8'));
}

async function waitFor(label, check, timeout = 12000) {
  const stop = Date.now() + timeout;
  while (Date.now() < stop) {
    const value = await check();
    if (value) return value;
    await delay(60);
  }
  throw new Error(`等待超时：${label}`);
}

function start(command, options, cwd, logfile, env) {
  const proc = spawn(command, options, { cwd, env, windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'] });
  const buffers = [];
  proc.stdout.on('data', chunk => buffers.push(chunk));
  proc.stderr.on('data', chunk => buffers.push(chunk));
  proc.on('error', error => { proc.startError = error; });
  proc.done = new Promise(resolve => proc.once('close', (code, signal) => resolve({ code, signal })))
    .then(async result => {
      await writeFile(logfile, Buffer.concat(buffers));
      return result;
    });
  return proc;
}

async function phase(directory, name) {
  await writeReplacing(path.join(directory, 'phase.txt'), name);
}

async function writeReplacing(target, value) {
  const temp = target + '.tmp';
  await writeFile(temp, value);
  for (let attempt = 0; ; attempt++) {
    try { await rename(temp, target); return; }
    catch (error) {
      if (!['EBUSY', 'EPERM', 'EACCES'].includes(error.code) || attempt >= 10) throw error;
      await delay(10);
    }
  }
}

async function prepare(dir) {
  const cwd = path.join(dir, 'workspace');
  const data = path.join(dir, 'data');
  const home = path.join(dir, 'profile');
  const magpie = path.join(home, '.config', 'magpie');
  const sessions = path.join(data, 'sessions');
  for (const folder of [cwd, sessions, magpie]) await mkdir(folder, { recursive: true });
  await writeFile(path.join(magpie, 'settings.json'), '{"port":1}');
  await writeFile(path.join(cwd, 'fixture.txt'), `${readMarker}\n` + 'local sample\n'.repeat(1000));
  await writeFile(path.join(data, 'settings.json'), JSON.stringify({
    notifications: false, suggestions: false, next_suggestion: false, memory_suggest: false,
    gateway_bodies: false,
  }));
  await writeFile(path.join(data, 'mcp.json'), JSON.stringify({ mcpServers: { fixture: {
    command: process.execPath,
    args: [path.join(root, 'tools', 'mock-mcp-server.mjs')],
    env: { MOCK_MCP_SCHEMA_TOOLS: '0' },
  } } }));
  for (let i = 0; i < coldCount; i++) {
    const id = `cold-${i}`;
    const timestamp = 1794780000000 + i;
    await writeFile(path.join(sessions, `${id}.json`), JSON.stringify({
      id, title: `Cold history ${i}`, cwd, agent: 'builtin', created_ms: timestamp, updated_ms: timestamp,
    }));
    const records = [
      { t: 'user', text: `Seed conversation ${i}` },
      event('agent_message_chunk', { text: 'Synthetic cold history.\n'.repeat(64) }),
      event('turn_ended', { stop_reason: 'end_turn' }),
    ];
    await writeFile(path.join(sessions, `${id}.jsonl`), records.map(record => JSON.stringify(record)).join('\n') + '\n');
  }
  return { cwd, data, home };
}

async function verifyLogs(data, completed) {
  const directory = path.join(data, 'sessions');
  const names = (await readdir(directory)).filter(name => name.endsWith('.json') && !name.startsWith('cold-'));
  const metas = await Promise.all(names.map(name => json(path.join(directory, name))));
  const fixtureText = Array.from({ length: chunks }, (_, i) => paragraph(i + 1)).join('');
  async function eventsOf(id) {
    const records = await readFile(path.join(directory, `${id}.jsonl`), 'utf8');
    return records.trimEnd().split('\n').map(JSON.parse).flatMap(record => record.event ? [record.event] : []);
  }
  const streamedText = events => events.filter(value => value.type === 'agent_message_chunk')
    .map(value => value.data.text).join('');
  let childLogs = 0;
  for (const { id, parent } of completed) {
    const events = await eventsOf(id);
    assert.equal(streamedText(events), fixtureText + `parent-${parent}-done`, '主会话日志里的正文顺序或内容有误');
    const childEvents = events.filter(value => value.type === 'child_session_closed');
    assert.equal(childEvents.length, children, '父会话终态计数须与子代理数一致');
    assert.equal(new Set(childEvents.map(value => value.data.child_session_id)).size, children, '子代理终态重复');
    assert(childEvents.every(value => value.data.outcome === 'completed'), '子代理未正常结束');
    for (const childEvent of childEvents) {
      const { call_id: callId, report } = childEvent.data;
      const found = /^child-(\d+)-(\d+)-done/m.exec(report ?? '');
      assert.equal(found?.[1], String(parent), '报告被归入错误的父会话');
      const childMeta = metas.find(meta => meta.origin?.parent_id === id && meta.origin?.call_id === callId);
      assert(childMeta?.archived, '找不到已归档的子会话');
      const childLog = await eventsOf(childMeta.id);
      const finished = events.filter(value => value.type === 'subagent_finished' && value.data.task === callId);
      assert(finished.length === 1 && events.indexOf(finished[0]) < events.indexOf(childEvent),
        '父会话子任务报告与子会话归档的顺序有误');
      assert.equal(streamedText(childLog), found[0] + '\n\n' + fixtureText, '子会话日志里的正文顺序或内容有误');
      childLogs++;
    }
  }
  return childLogs;
}

async function cancelDuringStream(call, token, requests) {
  const route = `sessions/${token}`;
  await call(`${route}/messages`, { text: 'parallel-bench:cancel:0:0', wait: false });
  const stream = await waitFor('取消夹具开始流式输出', () => requests.find(req => req.kind === 'cancel' && req.first));
  const stopped = Date.now();
  await call(`${route}/stop`, {});
  const acknowledged = Date.now();
  await waitFor('取消夹具归于空闲', async () => (await call(route)).session.status === 'idle');
  const idle = Date.now();
  await waitFor('已取消的模型流断开', () => stream.disconnected);
  return { stop_ack_ms: acknowledged - stopped, idle_observed_ms: idle - stopped, upstream_disconnect_ms: stream.disconnected - stopped };
}

function memorySummary(csv, started, finished) {
  const [header, ...lines] = csv.trim().split(/\r?\n/);
  const columns = header.split(',');
  const all = lines.map(line => Object.fromEntries(line.split(',').map((value, index) => [columns[index], Number(value)])));
  const rows = all.filter(row => row.epoch_ms >= started && row.epoch_ms <= finished);
  assert(rows.length >= 2, '负载期间的资源采样不足');
  const mib = bytes => Math.round(bytes / 1048576 * 100) / 100;
  return {
    samples: rows.length,
    max_sample_gap_ms: Math.max(0, ...rows.slice(1).map((row, i) => row.epoch_ms - rows[i].epoch_ms)),
    main_peak_private_mib: mib(Math.max(...rows.map(row => row.pb))),
    main_private_high_water_mib: mib(Math.max(...all.map(row => row.peak_pb))),
    sampled_tree_peak_private_mib: mib(Math.max(...rows.map(row => row.tree_pb))),
    sampled_tree_processes_max: Math.max(...rows.map(row => row.tree_count)),
    sampled_main_threads_max: Math.max(...rows.map(row => row.main_threads)),
    main_cpu_sample_delta_ms: rows.at(-1).cpu_ms - rows[0].cpu_ms,
    main_write_sample_delta_bytes: rows.at(-1).write_bytes - rows[0].write_bytes,
  };
}

function traceSummary(timeline, timing, probes) {
  assert.equal(timeline.dropped, 0, '分段时间线超出容量');
  const spanMs = span => (span.end_us - span.start_us) / 1000;
  const activeProbes = new Map(probes.map(probe => [probe.id, {}]));
  const byPhase = new Map();
  for (const span of timeline.entries) {
    assert(span.end_us >= span.start_us, '分段计时倒序');
    if (span.phase === 'input_paint') continue;
    if (span.probe !== null) {
      const pair = activeProbes.get(span.probe);
      assert(pair && !pair[span.phase], '探针编号或阶段重复');
      pair[span.phase] = span;
    } else if (span.end_us < timing.started * 1000 || span.start_us > timing.finished * 1000) {
      continue;
    }
    if (!byPhase.has(span.phase)) byPhase.set(span.phase, []);
    byPhase.get(span.phase).push(span);
  }
  const phases = Object.fromEntries([...byPhase].map(([name, spans]) => {
    const values = spans.map(spanMs);
    const longest = spans.reduce((a, b) => spanMs(a) > spanMs(b) ? a : b);
    return [name, {
      ...distribution(values), total_ms: values.reduce((sum, value) => sum + value, 0),
      slowest: { detail: longest.detail, at_us: longest.start_us },
    }];
  }));
  const events = {};
  for (const span of byPhase.get('event_apply') ?? []) {
    const entry = events[span.detail] ??= { count: 0, total_ms: 0, max_ms: 0 };
    const elapsed = spanMs(span);
    entry.count++;
    entry.total_ms += elapsed;
    entry.max_ms = Math.max(entry.max_ms, elapsed);
  }
  for (const pair of activeProbes.values()) {
    assert.deepEqual(Object.keys(pair).toSorted(), ['control_handle', 'control_queue', 'control_receive']);
  }
  const aligned = probes.map(probe => {
    const { control_receive, control_queue, control_handle } = activeProbes.get(probe.id);
    const overlap = span => Math.max(0,
      Math.min(span.end_us, control_queue.end_us) - Math.max(span.start_us, control_queue.start_us)) / 1000;
    const occupancy = name => (byPhase.get(name) ?? []).reduce((sum, span) => sum + overlap(span), 0);
    const overlapPhases = ['event_dispatch', 'event_apply', 'headless_draw', 'sidebar_sync', 'hub_sync',
      'session_lookup', 'linger_scan', 'log_open', 'log_append', 'log_flush', 'meta_save', 'control_waiters'];
    const overlap_ms = Object.fromEntries(overlapPhases.map(name => [name, occupancy(name)]));
    const receive = spanMs(control_receive);
    const queue = spanMs(control_queue);
    const handle = spanMs(control_handle);
    return { ...probe, receive_ms: receive, queue_ms: queue, handle_ms: handle,
      other_ms: probe.rtt_ms - receive - queue - handle, overlap_ms };
  });
  const sorted = aligned.toSorted((a, b) => a.rtt_ms - b.rtt_ms);
  const p95 = sorted[Math.ceil(sorted.length * 0.95) - 1];
  return { phases, events, p95, worst: sorted.slice(-5).reverse() };
}

function inputSummary(timeline, posted, timing) {
  assert.equal(posted.length, typingCount);
  const paint = timeline.entries.filter(span => span.phase === 'input_paint');
  assert.equal(paint.length, posted.length, '每个 WM_CHAR 探针都必须被输入框接收并绘制一次');
  const samples = posted.map((postUs, index) => {
    const probe = index + 1;
    const span = paint.find(row => row.probe === probe);
    assert(span && span.start_us >= postUs - 1000, `输入探针 ${probe} 的时钟未对齐`);
    return { probe, post_us: postUs, input_us: span.start_us, draw_us: span.end_us,
      post_to_input_ms: Math.max(0, (span.start_us - postUs) / 1000),
      input_to_draw_ms: (span.end_us - span.start_us) / 1000,
      post_to_draw_ms: Math.max(0, (span.end_us - postUs) / 1000) };
  });
  const active = samples.filter(sample => sample.post_us / 1000 >= timing.started && sample.post_us / 1000 <= timing.finished);
  assert(active.length >= 8, '与模型负载重叠的输入探针太少');
  return { samples, active_n: active.length,
    post_to_input_ms: distribution(active.map(row => row.post_to_input_ms)),
    input_to_draw_ms: distribution(active.map(row => row.input_to_draw_ms)),
    post_to_draw_ms: distribution(active.map(row => row.post_to_draw_ms)) };
}

async function run(count, round) {
  const dir = path.join(output, `sessions-${count}-round-${round}`);
  const { cwd, data, home } = await prepare(dir);
  const windowDir = path.join(dir, 'window');
  await mkdir(windowDir);
  const requests = [];
  const errors = [];
  const server = provider(requests, errors);
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  const env = Object.fromEntries(Object.entries(process.env).filter(([key]) =>
    !/^(CLAUDESKTOP_|ACP_)|^(http_proxy|https_proxy|all_proxy|no_proxy)$/i.test(key)));
  Object.assign(env, {
    USERPROFILE: home, HOME: home, CLAUDESKTOP_DATA_DIR: data,
    CLAUDESKTOP_HEADLESS: '1', CLAUDESKTOP_CONTROL: '1', CLAUDESKTOP_GATEWAY: '0',
    CLAUDESKTOP_PROTOCOL: 'anthropic', CLAUDESKTOP_KERNEL: 'builtin', ACP_CWD: cwd,
    CLAUDESKTOP_BASE_URL: `http://127.0.0.1:${server.address().port}/v1`,
    CLAUDESKTOP_MODEL: model, CLAUDESKTOP_API_KEY: 'local-test-key',
  });
  const tracePath = path.join(dir, 'trace.json');
  if (trace) env.CLAUDESKTOP_PARALLEL_TRACE = tracePath;
  if (input) env.CLAUDESKTOP_PARALLEL_INPUT = '1';
  if (eventBudget !== null) env.CLAUDESKTOP_EVENT_BUDGET_MS = String(eventBudget);
  const app = start(exe, [], cwd, path.join(dir, 'app.log'), env);
  let driver;
  let sampler;
  const ps = (file, directory, ...extra) => start('powershell.exe', [
    '-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', path.join(root, 'tools', file),
    '-ProcessId', String(app.pid), '-Directory', directory, ...extra,
  ], cwd, path.join(directory, `${file}.log`));
  let completed;
  let timing;
  const probes = [];
  let cancellation;
  let loadedCold;
  let driverLoop;
  let inputPosted;
  let commandId = 0;
  async function windowCommand(action, body = {}) {
    const id = ++commandId;
    await writeReplacing(path.join(windowDir, 'command.json'), JSON.stringify({ id, action, ...body }));
    if (action === 'close') return;
    return waitFor(`隐藏窗口操作 ${action}`, async () => {
      if (driver.exitCode !== null) throw new Error('隐藏窗口驱动退出');
      const response = await json(path.join(windowDir, 'response.json')).catch(() => null);
      if (response?.id !== id) return null;
      assert(response.hidden && !response.foreground && response.pid === app.pid);
      return response;
    });
  }
  try {
    const control = await waitFor('本地控制接口', async () => {
      if (app.startError) throw app.startError;
      if (app.exitCode !== null) throw new Error(`桌面进程提前退出：${app.exitCode}`);
      const info = await json(path.join(data, 'control.json')).catch(error => {
        if (error.code === 'ENOENT') return null;
        throw error;
      });
      return info?.pid === app.pid ? info : null;
    });
    assert.equal(new URL(control.url).hostname, '127.0.0.1');
    async function call(route, body, expected = 200, probeId) {
      const headers = { authorization: `Bearer ${control.token}`, 'content-type': 'application/json' };
      if (trace && probeId) headers['x-claudesktop-bench-id'] = String(probeId);
      const response = await fetch(new URL(`/v1/${route}`, control.url), {
        method: body === undefined ? 'GET' : 'POST',
        headers,
        body: body === undefined ? undefined : JSON.stringify(body),
        signal: AbortSignal.timeout(60000),
      });
      const result = await response.json();
      assert.equal(response.status, expected, JSON.stringify(result));
      return result;
    }
    const create = async activate => (await call('sessions', {
      kind: 'code', kernel: 'builtin', cwd, activate, mode: 'bypassPermissions',
    }, 201)).session.token;
    const send = async (token, text, activate = false, doneMarker = '') => {
      const route = `sessions/${token}`;
      const result = await call(`${route}/messages`, { text, activate, wait: true, timeout_ms: 45000 });
      assert(!result.timed_out, JSON.stringify(result).slice(0, 800));
      const done = session => session.status === 'idle' && session.last_reply?.endsWith(doneMarker);
      if (done(result.session)) return result.session;
      return waitFor(`会话 ${token} 完成`, async () => {
        const { session } = await call(route);
        assert.notEqual(session.status, 'failed', JSON.stringify(session).slice(0, 800));
        return done(session) ? session : null;
      }, 45000);
    };
    loadedCold = (await call('health')).session_count;
    assert(loadedCold >= coldCount, `只装入了 ${loadedCold} 个会话，冷历史样本应至少为 ${coldCount}`);
    driver = ps('gateway-desktop-driver.ps1', windowDir);
    const window = await waitFor('隐藏窗口检查', () => {
      if (driver.startError || driver.exitCode !== null) throw new Error('隐藏窗口驱动提前退出，详见 window/gateway-desktop-driver.ps1.log');
      return json(path.join(windowDir, 'ready.json')).catch(() => null);
    });
    assert.equal(window.pid, app.pid);
    await phase(dir, 'warmup');
    sampler = ps('hibernate-sample.ps1', dir, '-LiveTree');
    const warm = await create(false);
    await delay(700);
    const warmed = await send(warm, 'parallel-bench:warm:0:0');
    assert.equal(warmed.last_reply, 'warm-done');
    await waitFor('资源采样', async () => {
      if (sampler.startError || sampler.exitCode !== null) throw new Error('进程采样器提前退出，详见 hibernate-sample.ps1.log');
      const samples = await readFile(path.join(dir, 'memory.csv'), 'utf8').catch(() => '');
      return samples.trim().split('\n').length > 2;
    });
    const tokens = [];
    for (let i = 0; i < count; i++) tokens.push(await create(i === 0));
    if (input) await windowCommand('focus-input');
    const cancelToken = faults ? await create(false) : null;
    const times = [];
    for (let i = 0; i < 12; i++) {
      const since = performance.now();
      await call('health');
      times.push(performance.now() - since);
      await delay(40);
    }
    await phase(dir, 'active');
    const started = Date.now();
    const loop = monitorEventLoopDelay({ resolution: 10 });
    loop.enable();
    let measuring = true;
    let probeError;
    const probe = (async () => {
      while (measuring) {
        const id = probes.length + 1;
        const at = Date.now();
        const since = performance.now();
        await call('health', undefined, 200, id);
        probes.push({ id, at, rtt_ms: performance.now() - since });
        await delay(50);
      }
    })().catch(error => { probeError = error; });
    const submissions = tokens.map((token, index) => {
      const sent = Date.now();
      return send(token, `parallel-bench:parent:${index + 1}:0`, index === 0, `parent-${index + 1}-done`)
        .then(session => {
          assert(session.last_reply.endsWith(`parent-${index + 1}-done`), '主会话回复尾部缺失');
          return { id: session.id, parent: index + 1, sent, done: Date.now() };
        });
    });
    const typing = input
      ? windowCommand('type-probes', { count: typingCount, interval_ms: typingIntervalMs })
        .catch(error => ({ error }))
      : Promise.resolve(null);
    const cancel = cancelToken === null ? Promise.resolve(null)
      : cancelDuringStream(call, cancelToken, requests).catch(error => ({ error }));
    const settled = await Promise.allSettled(submissions);
    cancellation = await cancel;
    const finished = Date.now();
    measuring = false;
    await probe;
    loop.disable();
    const inputResult = await typing;
    if (inputResult?.error) throw inputResult.error;
    inputPosted = inputResult?.input_posted_us;
    driverLoop = { n: loop.count, p50: loop.percentile(50) / 1e6, p95: loop.percentile(95) / 1e6, max: loop.max / 1e6 };
    if (probeError) throw probeError;
    if (cancellation?.error) throw cancellation.error;
    assert.deepEqual(errors, []);
    for (const result of settled) if (result.status === 'rejected') throw result.reason;
    completed = settled.map(result => result.value);
    timing = { started, finished, baseline: times };
    await phase(dir, 'recovery');
    await delay(650);
  } finally {
    try {
      if (sampler) await writeFile(path.join(dir, 'sample.stop'), 'stop');
      if (driver && app.exitCode === null) {
        await windowCommand('close');
        const closed = await Promise.race([app.done, delay(5000, null, { ref: false })]);
        if (completed) assert.deepEqual(closed, { code: 0, signal: null }, '隐藏窗口未正常退出');
      }
    } finally {
      if (app.exitCode === null) app.kill();
      if (driver && driver.exitCode === null && !completed) driver.kill();
      if (sampler && sampler.exitCode === null && !completed) sampler.kill();
      server.closeAllConnections();
      await new Promise(resolve => server.close(resolve));
      await Promise.all([app.done, driver?.done, sampler?.done]);
      await writeFile(path.join(dir, 'requests.json'), JSON.stringify({ requests, errors }, null, 2));
    }
  }
  assert.deepEqual(await driver.done, { code: 0, signal: null }, '隐藏窗口校验失败');
  assert.deepEqual(await sampler.done, { code: 0, signal: null }, '进程采样失败');
  const terminalLogs = await verifyLogs(data, completed);
  assert.equal(terminalLogs, count * children);
  const active = requests.filter(request => ['parent', 'child'].includes(request.kind));
  const parentRequests = active.filter(request => request.kind === 'parent');
  const retries = parentRequests.filter(request => request.status === 429);
  if (faults) assert.equal(retries.length, count);
  const writes = await readFile(path.join(dir, 'memory.csv'), 'utf8');
  assert(active.every(request => Number.isFinite(request.finishTick)), '存在未结束的模型请求');
  const moments = active.flatMap(request => [[request.arrivalTick, 1], [request.finishTick, -1]])
    .sort(([a, aOrder], [b, bOrder]) => a - b || aOrder - bOrder);
  let inFlight = 0;
  let peakInFlight = 0;
  for (const [, delta] of moments) peakInFlight = Math.max(peakInFlight, inFlight += delta);
  assert.equal(inFlight, 0);
  const result = {
    count, children, coldCount, loaded_sessions_at_discovery: loadedCold, round, sha256,
    event_budget_ms: eventBudget,
    parent_completions: count, verified_child_logs: terminalLogs,
    measured_requests: active.length, max_inflight_model_requests: peakInFlight,
    injected_429: retries.length, cancellation,
    wall_ms: timing.finished - timing.started,
    control_idle_rtt_ms: distribution(timing.baseline),
    control_active_rtt_ms: distribution(probes.map(probe => probe.rtt_ms)),
    driver_event_loop_interval_ms: driverLoop,
    parent_turn_ms: distribution(completed.map(item => item.done - item.sent)),
    parent_first_request_ms: distribution(completed.map(item => parentRequests.find(req => Number(req.parent) === item.parent).arrived - item.sent)),
    parent_final_response_to_idle_ms: distribution(completed.map(item => item.done - parentRequests.find(req => Number(req.parent) === item.parent && req.final).finished)),
    model_request_bytes: distribution(active.map(request => request.bytes)),
    memory: memorySummary(writes, timing.started, timing.finished),
  };
  if (trace) {
    const timeline = await json(tracePath);
    const stages = traceSummary(timeline, timing, probes);
    result.event_yields = stages.phases.event_yield?.n ?? 0;
    if (eventBudget === 0) assert.equal(result.event_yields, 0);
    if (input) {
      const { samples, ...stats } = inputSummary(timeline, inputPosted, timing);
      result.input = stats;
      await writeFile(path.join(dir, 'input.json'), JSON.stringify({ samples, ...stats }, null, 2));
    }
    await writeFile(path.join(dir, 'trace-summary.json'), JSON.stringify(stages, null, 2));
  }
  await writeFile(path.join(dir, 'latency.json'), JSON.stringify({ completed, probes, ...timing }, null, 2));
  await writeFile(path.join(dir, 'result.json'), JSON.stringify(result, null, 2));
  console.log(JSON.stringify(result));
  return result;
}

const results = [];
await writeFile(path.join(output, 'config.json'), JSON.stringify(config, null, 2));
console.log(output);
for (let round = 1; round <= rounds; round++) {
  const order = round % 2 ? sessionCounts : sessionCounts.toReversed();
  for (const count of order) {
    results.push(await run(count, round));
    await writeFile(path.join(output, 'summary.json'), JSON.stringify({ config, results }, null, 2));
  }
}
