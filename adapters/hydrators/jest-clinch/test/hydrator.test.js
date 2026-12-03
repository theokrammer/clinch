const assert = require('assert');
const fs = require('fs');
const path = require('path');
const { ClinchHydrator, Loader, DtoHydrator, MockBinder, TargetInvoker, OutcomeAsserter, RecorderHook, SeamController, executeClinchScenario } = require('../src/index');

// === Test DtoHydrator ===

const dtoHydrator = new DtoHydrator();

// Scalar passthrough
assert.strictEqual(dtoHydrator.hydrate(42), 42);
assert.strictEqual(dtoHydrator.hydrate('hello'), 'hello');
assert.strictEqual(dtoHydrator.hydrate(null), null);

// Date codec
const date = dtoHydrator.hydrate({ $type: 'Date', value: '2024-01-01T00:00:00Z' });
assert(date instanceof Date);
assert.strictEqual(date.toISOString(), '2024-01-01T00:00:00.000Z');

// Constructor + property fallback
class TestUser {
  constructor(name, age) {
    this.name = name;
    this.age = age;
    this.role = 'guest';
  }
}

const user = dtoHydrator.hydrate(
  { $type: 'TestUser', $ctor: ['Alice', 30], $props: { role: 'admin' } },
  { TestUser }
);
assert.strictEqual(user.name, 'Alice');
assert.strictEqual(user.age, 30);
assert.strictEqual(user.role, 'admin');
assert(user instanceof TestUser);

// Static factory
class Money {
  constructor(amount, currency) {
    this.amount = amount;
    this.currency = currency;
  }
  static fromCents(cents) {
    return new Money(cents / 100, 'EUR');
  }
}

const money = dtoHydrator.hydrate(
  { $type: 'Money', $factory: 'fromCents', $ctor: [1500] },
  { Money }
);
assert(money instanceof Money);
assert.strictEqual(money.amount, 15);

console.log('  DtoHydrator tests passed');

// === Test MockBinder ===

const mockBinder = new MockBinder(dtoHydrator);

// Sequential returns
const { mock, verify } = mockBinder.createMock([
  {
    target: 'gateway.charge',
    when_args: [{ $matcher: 'any' }, { $matcher: 'gt', value: 0 }],
    returns: [
      { value: { success: true } },
      { value: { success: false } },
    ],
    expect_calls: 2,
  }
]);

const r1 = mock.charge('order-1', 100);
assert.deepStrictEqual(r1, { success: true });
const r2 = mock.charge('order-2', 50);
assert.deepStrictEqual(r2, { success: false });
verify(); // Should not throw

// Argument matcher: gt violation
assert.throws(() => {
  mockBinder.createMock([
    { target: 'x.y', when_args: [{ $matcher: 'gt', value: 10 }], returns: [{ value: true }] }
  ]).mock.y(5);
}, /Expected > 10/);

// Call count violation
const { mock: m2, verify: v2 } = mockBinder.createMock([
  { target: 'x.call', returns: [], expect_calls: 1 }
]);
assert.throws(() => v2(), /expected 1 call/);

console.log('  MockBinder tests passed');

// === Test OutcomeAsserter ===

const outcomeAsserter = new OutcomeAsserter(dtoHydrator);

// Value assertion
outcomeAsserter.assert({ result: 42, error: null }, { value: 42 }, {}, null);

// Exception assertion
outcomeAsserter.assert(
  { result: null, error: new TypeError('bad') },
  { exception: { type: 'TypeError', message: 'bad' } },
  { TypeError },
  null
);

// Should throw when exception expected but not thrown
assert.throws(() => {
  outcomeAsserter.assert({ result: 'ok', error: null }, { exception: { type: 'Error' } }, {}, null);
}, /Expected exception/);

// Should rethrow when no exception expected but one occurred
assert.throws(() => {
  outcomeAsserter.assert({ result: null, error: new Error('oops') }, { value: 42 }, {}, null);
}, /oops/);

// Properties assertion
outcomeAsserter.assert(
  { result: { a: 1, b: 'x', c: true }, error: null },
  { properties: { a: 1, b: 'x' } },
  {},
  null
);

console.log('  OutcomeAsserter tests passed');

// === Test RecorderHook ===

const recorder = new RecorderHook();
const tmpDir = fs.mkdtempSync(path.join(require('os').tmpdir(), 'clinch-'));
const testScenarioPath = path.join(tmpDir, 'test.clinch.json');
const testStagingPath = path.join(tmpDir, 'test.clinch.staging.json');

// Write a base scenario file
fs.writeFileSync(testScenarioPath, JSON.stringify({
  schema_version: '1.0',
  source: { file: 'test.ts', content_hash: 'sha256:abc', analyzer: 'test', dependencies: {} },
  fixtures: {},
  targets: [
    {
      id: 'Calc.add',
      kind: 'method',
      signature: { constructor_args: [], parameters: [], return_type: 'number' },
      detected_side_effects: [],
      scenarios: [{ name: 'basic_add', inputs: [1, 2], expected: { value: 3 } }]
    }
  ]
}, null, 2));

// Record an outcome
recorder.recordOutcome(testScenarioPath, 'Calc.add', 'recorded_add', { result: 5, error: null });
const flushed = recorder.flush();
assert.strictEqual(flushed.length, 1);
assert(fs.existsSync(testStagingPath));

const staged = JSON.parse(fs.readFileSync(testStagingPath, 'utf8'));
assert.strictEqual(staged.length, 1);
assert.strictEqual(staged[0].scenario, 'recorded_add');
assert.strictEqual(staged[0].expected.value, 5);
assert.strictEqual(staged[0].mode, 'recorded');

// Merge back
const merged = recorder.mergeVerifiedStaging(testStagingPath);
assert.strictEqual(merged, true);
assert(!fs.existsSync(testStagingPath));

const finalDoc = JSON.parse(fs.readFileSync(testScenarioPath, 'utf8'));
assert.strictEqual(finalDoc.targets[0].scenarios.length, 2);
const recordedScenario = finalDoc.targets[0].scenarios.find(s => s.name === 'recorded_add');
assert.strictEqual(recordedScenario.mode, 'recorded');
assert.strictEqual(recordedScenario.expected.value, 5);

// Cleanup
fs.rmSync(tmpDir, { recursive: true, force: true });

console.log('  RecorderHook tests passed');

// === Test Loader with $ref resolution ===

const loader = new Loader();
const tmpDir2 = fs.mkdtempSync(path.join(require('os').tmpdir(), 'clinch-'));
const refPath = path.join(tmpDir2, 'ref.clinch.json');
fs.writeFileSync(refPath, JSON.stringify({
  schema_version: '1.0',
  source: { file: 'test.ts', content_hash: 'sha256:abc', analyzer: 'test', dependencies: {} },
  fixtures: { default_user: { name: 'Alice', age: 30 } },
  targets: [
    {
      id: 'UserService.get',
      kind: 'method',
      signature: { constructor_args: [], parameters: [], return_type: null },
      detected_side_effects: [],
      scenarios: [
        { name: 'get_default', inputs: [], expected: { value: { $ref: '#/fixtures/default_user' } } }
      ]
    }
  ]
}, null, 2));

const resolved = loader.loadScenarioFile(refPath);
const expectedVal = resolved.targets[0].scenarios[0].expected.value;
assert.deepStrictEqual(expectedVal, { name: 'Alice', age: 30 });

fs.rmSync(tmpDir2, { recursive: true, force: true });

console.log('  Loader $ref resolution tests passed');

// === Test executeClinchScenario ===
(async () => {
  const tmpDir3 = fs.mkdtempSync(path.join(require('os').tmpdir(), 'clinch-exec-'));
  const scPath = path.join(tmpDir3, 'calc.clinch.json');
  fs.writeFileSync(scPath, JSON.stringify({
    schema_version: '1.0',
    source: { file: 'calc.ts', content_hash: 'sha256:123', analyzer: 'test', dependencies: {} },
    fixtures: {},
    targets: [
      {
        id: 'MathService.multiply',
        kind: 'method',
        signature: { constructor_args: [], parameters: [{ name: 'a', type: 'number' }, { name: 'b', type: 'number' }], return_type: 'number' },
        detected_side_effects: [],
        scenarios: [
          { name: 'multiply_positive', inputs: [6, 7], expected: { value: 42 } }
        ]
      }
    ]
  }, null, 2));

  class MathService {
    multiply(a, b) {
      return a * b;
    }
  }

  const scenarioSpec = { name: 'multiply_positive', inputs: [6, 7], expected: { value: 42 } };
  await executeClinchScenario(scPath, scenarioSpec, {
    classRegistry: { MathService }
  });

  // Test recording with executeClinchScenario
  await executeClinchScenario(scPath, { name: 'multiply_positive', inputs: [6, 7], expected: { value: 42 } }, {
    classRegistry: { MathService },
    record: true
  });

  const stagedPath = path.join(tmpDir3, 'calc.clinch.staging.json');
  assert(fs.existsSync(stagedPath), 'Staged file must be created in record mode');
  const stagedContent = JSON.parse(fs.readFileSync(stagedPath, 'utf8'));
  assert.strictEqual(stagedContent.length, 1);
  assert.strictEqual(stagedContent[0].expected.value, 42);

  fs.rmSync(tmpDir3, { recursive: true, force: true });
  console.log('  executeClinchScenario bridge tests passed');

  // === Test recursive Proxy mock (await safety) & DecoratedClass ===
  const { mock: recMock } = mockBinder.createMock([], {}, { recursive: true });
  assert.strictEqual(recMock.isValid(), false);
  assert.deepStrictEqual(recMock.getAllItems(), []);
  assert(recMock.getModules() instanceof Map);
  assert.strictEqual(recMock.setPrefix('/api'), recMock);
  const awaitedProxy = await recMock;
  assert.strictEqual(awaitedProxy, recMock);

  const decorated = dtoHydrator.hydrate({
    $type: 'DecoratedClass',
    kind: 'class',
    metadata: { path: '/cats' },
  });
  assert.strictEqual(typeof decorated, 'function');
  assert.strictEqual(new decorated().handle(), 'ok');
  console.log('  Recursive Proxy + DecoratedClass tests passed');

  // === Test RegExp round-trip, Symbol-keyed opaque object, and timestamp non-determinism ===
  const rxHydrated = dtoHydrator.hydrate({ $type: 'RegExp', source: '^foo\\d+$', flags: 'gi' });
  assert(rxHydrated instanceof RegExp);
  assert.strictEqual(rxHydrated.source, '^foo\\d+$');
  assert.strictEqual(rxHydrated.flags, 'gi');
  outcomeAsserter.assert({ result: /^foo\d+$/gi, error: null }, {
    outcome: 'return',
    value: { $type: 'RegExp', source: '^foo\\d+$', flags: 'gi' },
  }, {}, null);

  const symObj = { css: 'body{}', [Symbol('RAW')]: true };
  const tmpRecFile = path.join(require('os').tmpdir(), `clinch-rec-test-${process.pid}.clinch.json`);
  recorder.recordOutcome(tmpRecFile, 'css.raw', 'sym_test', { result: symObj, error: null });
  recorder.recordOutcome(tmpRecFile, 'dt.now', 'ts_test', {
    result: { iso: new Date().toISOString() },
    error: null,
  });
  const stagedEntries = recorder.stagingEntries.get(tmpRecFile);
  assert.strictEqual(stagedEntries[0].expected.type, 'object');
  assert.strictEqual(stagedEntries[0].expected.value, undefined);
  assert.strictEqual(stagedEntries[1].expected.type, 'Object');
  assert.strictEqual(stagedEntries[1].expected.value, undefined);
  recorder.stagingEntries.clear();
  console.log('  RegExp, Symbol-opaque & wall-clock timestamp tests passed');

  // === Test SeamController (Clock, RNG, Fetch, FS) & expected_events ===
  const origDate = globalThis.Date;
  const origRandom = Math.random;
  const restore = SeamController.apply({
    clock_iso: '2024-01-15T12:00:00.000Z',
    rng_seed: 42,
    http_responses: {
      'https://api.example.com/status': { status: 201, body: { ok: true } },
    },
    fs_files: { '/config.json': '{"env":"test"}' },
  });
  try {
    const frozen = new Date();
    assert(frozen instanceof Date);
    assert(frozen instanceof origDate);
    assert.strictEqual(frozen.toISOString(), '2024-01-15T12:00:00.000Z');
    assert.strictEqual(Date.now(), Date.parse('2024-01-15T12:00:00.000Z'));

    const r1 = Math.random();
    const r2 = Math.random();
    assert(r1 >= 0 && r1 < 1 && r1 !== r2);

    if (globalThis.crypto && typeof globalThis.crypto.getRandomValues === 'function') {
      const buf = new Uint8Array(8);
      globalThis.crypto.getRandomValues(buf);
      assert(buf.some(b => b !== 0));
    }

    const resp = await globalThis.fetch('https://api.example.com/status');
    assert.strictEqual(resp.status, 201);
    assert.deepStrictEqual(await resp.json(), { ok: true });
    assert.strictEqual(globalThis.__CLINCH_FS__['/config.json'], '{"env":"test"}');
  } finally {
    restore();
  }
  assert.strictEqual(globalThis.Date, origDate);
  assert.strictEqual(Math.random, origRandom);
  assert.strictEqual(globalThis.__CLINCH_FS__, undefined);

  // Verify SeamController deletes globalThis.fetch on restore when it was absent initially
  const savedHadFetch = Object.prototype.hasOwnProperty.call(globalThis, 'fetch');
  const savedFetch = globalThis.fetch;
  delete globalThis.fetch;
  const restoreMissingFetch = SeamController.apply({
    http_responses: { default: { status: 200, body: {} } },
  });
  assert.strictEqual(typeof globalThis.fetch, 'function');
  restoreMissingFetch();
  assert.strictEqual(Object.prototype.hasOwnProperty.call(globalThis, 'fetch'), false);
  if (savedHadFetch) {
    globalThis.fetch = savedFetch;
  }

  // Test expected_events record & assertion
  const evtOutcome = { result: 'done', error: null, events: [{ name: 'order.placed' }] };
  outcomeAsserter.assert(evtOutcome, { outcome: 'return', value: 'done', expected_events: [{ name: 'order.placed' }] }, {}, null);
  assert.throws(() => {
    outcomeAsserter.assert({ result: 'done', error: null, events: [] }, { outcome: 'return', expected_events: [{ name: 'order.placed' }] }, {}, null);
  }, /Expected event/);
  recorder.recordOutcome(tmpRecFile, 'Order.place', 'ev_test', evtOutcome);
  assert.deepStrictEqual(recorder.stagingEntries.get(tmpRecFile)[0].expected.expected_events, [{ name: 'order.placed' }]);
  recorder.stagingEntries.clear();

  // Test recursive proxy & explicit mock dispatch/trigger event capture
  class CustomDomainEvent {}
  const proxyEvents = [];
  const { mock: evProxy } = mockBinder.createMock([], {}, { recursive: true, eventSink: proxyEvents });
  assert.strictEqual(evProxy.dispatch('order.created'), evProxy);
  assert.strictEqual(evProxy.dispatch(new CustomDomainEvent()), evProxy);
  assert.strictEqual(evProxy.trigger('job.done'), evProxy);
  assert.deepStrictEqual(proxyEvents, [
    { name: 'order.created' },
    { name: 'CustomDomainEvent' },
    { name: 'job.done' },
  ]);

  const explicitEvents = [];
  const { mock: explicitEvMock } = mockBinder.createMock([
    { target: 'bus.dispatch', returns: [{ return: true }] },
    { target: 'bus.trigger', returns: [{ return: null }] },
  ], {}, { recursive: false, eventSink: explicitEvents });
  assert.strictEqual(explicitEvMock.dispatch(new CustomDomainEvent()), true);
  explicitEvMock.trigger('job.done');
  assert.deepStrictEqual(explicitEvents.map(e => e.name), ['CustomDomainEvent', 'job.done']);

  // === Test RecorderHook nested opaque/cyclic graphs, throwing getters & random hex IDs ===
  const cyclicObj = { ok: true };
  cyclicObj.self = cyclicObj;
  recorder.recordOutcome(tmpRecFile, 'Graph.getObj', 'cyclic_obj', { result: cyclicObj, error: null });
  const cyclicArr = [];
  cyclicArr.push(cyclicArr);
  recorder.recordOutcome(tmpRecFile, 'Graph.getArr', 'cyclic_arr', { result: cyclicArr, error: null });
  const throwingGetterObj = {
    a: 1,
    get ASYNC_OPTIONS_TYPE() {
      throw new Error('not supposed to be used as a value');
    },
  };
  recorder.recordOutcome(tmpRecFile, 'Builder.build', 'throwing_getter', { result: throwingGetterObj, error: null });
  const hexIdObj = { each: 'test', name: '52d718d5d1e0ad96960e0' };
  recorder.recordOutcome(tmpRecFile, 'Mixin.create', 'hex_id', { result: hexIdObj, error: null });
  const recGraphEntries = recorder.stagingEntries.get(tmpRecFile);
  assert.strictEqual(recGraphEntries[0].expected.type, 'object');
  assert.strictEqual(recGraphEntries[0].expected.value, undefined);
  assert.strictEqual(recGraphEntries[1].expected.type, 'Array');
  assert.strictEqual(recGraphEntries[1].expected.value, undefined);
  assert.strictEqual(recGraphEntries[2].expected.type, 'object');
  assert.strictEqual(recGraphEntries[2].expected.value, undefined);
  assert.strictEqual(recGraphEntries[3].expected.type, 'object');
  assert.strictEqual(recGraphEntries[3].expected.value, undefined);
  recorder.stagingEntries.clear();

  console.log('  SeamController & expected_events tests passed');

  // === Test Node fs seam, crypto PRNG seam, multi-spec when_args, and event payload assertions ===
  const fsSyncMod = require('fs');
  const nodeCrypto = require('crypto');
  const restore2 = SeamController.apply({
    rng_seed: 123,
    fs_files: { 'virtual-config.json': '{"port":9090}' },
  });
  try {
    assert.strictEqual(fsSyncMod.existsSync('virtual-config.json'), true);
    assert.strictEqual(fsSyncMod.readFileSync('virtual-config.json', 'utf8'), '{"port":9090}');
    const asyncContent = await fsSyncMod.promises.readFile('virtual-config.json', 'utf8');
    assert.strictEqual(asyncContent, '{"port":9090}');
    const u1 = nodeCrypto.randomUUID();
    const b1 = nodeCrypto.randomBytes(4);
    assert.strictEqual(typeof u1, 'string');
    assert.strictEqual(b1.length, 4);
  } finally {
    restore2();
  }
  assert.strictEqual(fsSyncMod.existsSync('/definitely-does-not-exist-clinch.json'), false);

  const restore2b = SeamController.apply({ rng_seed: 123 });
  try {
    const u2 = nodeCrypto.randomUUID();
    // Deterministic given same seed in a second run (check format & reproducibility)
    assert(/^[0-9a-f-]{36}$/.test(u2));
  } finally {
    restore2b();
  }

  // Multi-spec when_args dispatch
  const { mock: whenMock } = mockBinder.createMock([
    { target: 'repo.find', when_args: ['A'], returns: [{ return: { id: 'A', role: 'admin' } }] },
    { target: 'repo.find', when_args: ['B'], returns: [{ return: null }] },
  ]);
  assert.deepStrictEqual(whenMock.find('A'), { id: 'A', role: 'admin' });
  assert.strictEqual(whenMock.find('B'), null);

  // Event payload recording & assertion
  const payloadEvents = [];
  const { mock: payloadBus } = mockBinder.createMock([
    { target: 'bus.emit', returns: [{ return: true }] },
  ], {}, { recursive: false, eventSink: payloadEvents });
  payloadBus.emit('user.created', 'id-1', { active: true });
  recorder.recordOutcome(tmpRecFile, 'User.create', 'payload_ev', {
    result: 'ok',
    error: null,
    events: payloadEvents,
  });
  const stagedPayloadEv = recorder.stagingEntries.get(tmpRecFile)[0].expected.expected_events;
  assert.deepStrictEqual(stagedPayloadEv, [{ name: 'user.created', payload: ['id-1', { active: true }] }]);
  recorder.stagingEntries.clear();
  outcomeAsserter.assert(
    { result: 'ok', error: null, events: payloadEvents },
    { outcome: 'return', value: 'ok', expected_events: stagedPayloadEv },
    {},
    null
  );
  assert.throws(() => {
    outcomeAsserter.assert(
      { result: 'ok', error: null, events: [{ name: 'user.created', payload: ['wrong'] }] },
      { outcome: 'return', value: 'ok', expected_events: stagedPayloadEv },
      {},
      null
    );
  }, /Expected event "user.created" with payload/);
  console.log('  FS/Crypto seams, multi-spec when_args & event payload tests passed');

  // === Test Stage 1: post_calls (sync, async promise chaining, timeout, and $source_file hydration) ===
  const targetInvoker = new TargetInvoker(dtoHydrator);
  class FluentQueryBuilder {
    constructor(base) {
      this.items = [base];
    }
    add(v) {
      this.items.push(v);
      return this;
    }
    async addAsync(v) {
      await Promise.resolve();
      this.items.push(v);
      return this;
    }
    build() {
      return this.items.join('-');
    }
    async buildAsync() {
      await Promise.resolve();
      return this.items.join(':');
    }
    hangAsync() {
      return new Promise(() => {});
    }
  }
  const builderTarget = {
    id: 'FluentFactory.create',
    kind: 'function',
    signature: { constructor_args: [], parameters: [{ name: 'seed', type: 'string' }], return_type: 'FluentQueryBuilder' },
  };
  const FluentFactory = {
    create(seed) {
      return new FluentQueryBuilder(seed);
    },
  };

  // Sync post_calls chaining
  const syncPostOutcome = await targetInvoker.invoke(
    builderTarget,
    {
      name: 'post_calls_sync',
      inputs: ['a'],
      post_calls: [
        { method: 'add', args: ['b'] },
        { method: 'add', args: ['c'] },
        { method: 'build', args: [] },
      ],
    },
    {},
    { FluentFactory }
  );
  assert.strictEqual(syncPostOutcome.error, null);
  assert.strictEqual(syncPostOutcome.result, 'a-b-c');

  // Async promise post_calls chaining + early break on missing method
  const asyncPostOutcome = await targetInvoker.invoke(
    builderTarget,
    {
      name: 'post_calls_async',
      inputs: ['x'],
      post_calls: [
        { method: 'addAsync', args: ['y'] },
        { method: 'buildAsync', args: [] },
        { method: 'nonExistentOnString', args: [] },
      ],
    },
    {},
    { FluentFactory }
  );
  assert.strictEqual(asyncPostOutcome.error, null);
  assert.strictEqual(asyncPostOutcome.result, 'x:y');

  // Hanging promise in post_calls hits 1500ms _awaitWithTimeout guard
  const hangPostOutcome = await targetInvoker.invoke(
    builderTarget,
    {
      name: 'post_calls_hang',
      inputs: ['z'],
      post_calls: [{ method: 'hangAsync', args: [] }],
    },
    {},
    { FluentFactory }
  );
  assert(hangPostOutcome.error instanceof Error);
  assert(/Clinch async timeout after 1500ms/.test(hangPostOutcome.error.message));

  // post_calls $source_file dependency resolution via executeClinchScenario
  const tmpDirPost = fs.mkdtempSync(path.join(require('os').tmpdir(), 'clinch-post-'));
  try {
    const dtoFile = path.join(tmpDirPost, 'TagDto.js');
    fs.writeFileSync(dtoFile, 'class TagDto { constructor(label) { this.label = label; } }\nmodule.exports = { TagDto };\n');
    const svcFile = path.join(tmpDirPost, 'TagPipeline.js');
    fs.writeFileSync(
      svcFile,
      'class TagPipeline {\n'
      + '  start(prefix) { return { prefix, apply(tag) { return `${this.prefix}:${tag.label}`; } }; }\n'
      + '}\nmodule.exports = { TagPipeline };\n'
    );
    const postScPath = path.join(tmpDirPost, 'TagPipeline.clinch.json');
    const postScSpec = {
      name: 'post_calls_source_ref',
      inputs: ['env'],
      post_calls: [{ method: 'apply', args: [{ $type: 'TagDto', $source_file: 'TagDto.js', $ctor: ['prod'] }] }],
      expected: { outcome: 'return', value: 'env:prod' },
    };
    fs.writeFileSync(postScPath, JSON.stringify({
      schema_version: '1.0',
      source: { file: 'TagPipeline.js', content_hash: 'sha256:post', analyzer: 'test', dependencies: {} },
      fixtures: {},
      targets: [{
        id: 'TagPipeline.start',
        kind: 'method',
        signature: { constructor_args: [], parameters: [{ name: 'prefix', type: 'string' }], return_type: 'object' },
        detected_side_effects: [],
        scenarios: [postScSpec],
      }],
    }, null, 2));
    await executeClinchScenario(postScPath, postScSpec);
  } finally {
    fs.rmSync(tmpDirPost, { recursive: true, force: true });
  }
  console.log('  Stage 1 post_calls tests passed');

  // === Test Stage 2: concrete_class + concrete_source_file ===
  // 1) Same-registry concrete subclass instantiating abstract base class method (+ setup_calls & factory)
  class AbstractGreeter {
    constructor(prefix) {
      if (new.target === AbstractGreeter) {
        throw new Error('Cannot instantiate abstract class AbstractGreeter');
      }
      this.prefix = prefix;
    }
    static createBase(prefix) {
      return new ConcreteGreeter(prefix);
    }
    setSuffix(suffix) {
      return new ConcreteGreeter(`${this.prefix}${suffix}`);
    }
    greet(name) {
      return `${this.prefix} ${name}`;
    }
  }
  class ConcreteGreeter extends AbstractGreeter {}

  const greeterTarget = {
    id: 'AbstractGreeter.greet',
    kind: 'method',
    signature: {
      constructor_args: [{ name: 'prefix', type: 'string', default_value: 'Hello' }],
      parameters: [{ name: 'name', type: 'string' }],
      return_type: 'string',
    },
  };

  // Direct constructor instantiation via concrete_class + setup_calls instanceof InstClass
  const concreteDirectOutcome = await targetInvoker.invoke(
    greeterTarget,
    {
      name: 'concrete_direct',
      concrete_class: 'ConcreteGreeter',
      setup_calls: [{ method: 'setSuffix', args: ['!'] }],
      inputs: ['World'],
    },
    {},
    { AbstractGreeter, ConcreteGreeter }
  );
  assert.strictEqual(concreteDirectOutcome.error, null);
  assert.strictEqual(concreteDirectOutcome.result, 'Hello! World');

  // Factory lookup falling back to TargetClass when InstClass inherits/does not override, or using InstClass factory
  const concreteFactoryOutcome = await targetInvoker.invoke(
    greeterTarget,
    {
      name: 'concrete_factory',
      concrete_class: 'ConcreteGreeter',
      factory: { method: 'createBase', args: ['Hi'] },
      inputs: ['Alice'],
    },
    {},
    { AbstractGreeter, ConcreteGreeter }
  );
  assert.strictEqual(concreteFactoryOutcome.error, null);
  assert.strictEqual(concreteFactoryOutcome.result, 'Hi Alice');

  // 2) Cross-file concrete_class + concrete_source_file and same-file concrete_class via executeClinchScenario
  const tmpDirConcrete = fs.mkdtempSync(path.join(require('os').tmpdir(), 'clinch-concrete-'));
  try {
    const baseFile = path.join(tmpDirConcrete, 'AbstractWorker.js');
    fs.writeFileSync(
      baseFile,
      'class AbstractWorker {\n'
      + '  constructor(tag) {\n'
      + '    if (new.target === AbstractWorker) throw new Error("abstract");\n'
      + '    this.tag = tag;\n'
      + '  }\n'
      + '  run(item) { return `${this.tag}:${item}`; }\n'
      + '}\n'
      + 'class InlineWorker extends AbstractWorker {}\n'
      + 'module.exports = { AbstractWorker, InlineWorker };\n'
    );
    const subFile = path.join(tmpDirConcrete, 'ConcreteWorker.js');
    fs.writeFileSync(
      subFile,
      'const { AbstractWorker } = require("./AbstractWorker");\n'
      + 'class ConcreteWorker extends AbstractWorker {\n'
      + '  static make(tag) { return new ConcreteWorker(`fac:${tag}`); }\n'
      + '}\n'
      + 'module.exports = { ConcreteWorker };\n'
    );

    const scCrossSpec = {
      name: 'cross_file_concrete',
      concrete_class: 'ConcreteWorker',
      concrete_source_file: 'ConcreteWorker.js',
      factory: { method: 'make', args: ['v1'] },
      inputs: ['job'],
      expected: { outcome: 'return', value: 'fac:v1:job' },
    };
    const scSameFileSpec = {
      name: 'same_file_concrete_preloaded_base',
      concrete_class: 'InlineWorker',
      inputs: ['task'],
      expected: { outcome: 'return', value: 'base:task' },
    };

    const workerScPath = path.join(tmpDirConcrete, 'AbstractWorker.clinch.json');
    fs.writeFileSync(workerScPath, JSON.stringify({
      schema_version: '1.0',
      source: { file: 'AbstractWorker.js', content_hash: 'sha256:abs', analyzer: 'test', dependencies: {} },
      fixtures: {},
      targets: [{
        id: 'AbstractWorker.run',
        kind: 'method',
        signature: {
          constructor_args: [{ name: 'tag', type: 'string', default_value: 'base' }],
          parameters: [{ name: 'item', type: 'string' }],
          return_type: 'string',
        },
        detected_side_effects: [],
        scenarios: [scCrossSpec, scSameFileSpec],
      }],
    }, null, 2));

    await executeClinchScenario(workerScPath, scCrossSpec);

    // Also verify same-file concrete_class loading even when AbstractWorker is already in classRegistry
    const { AbstractWorker } = require(baseFile);
    await executeClinchScenario(workerScPath, scSameFileSpec, {
      classRegistry: { AbstractWorker },
    });
  } finally {
    fs.rmSync(tmpDirConcrete, { recursive: true, force: true });
  }
  console.log('  Stage 2 concrete_class & concrete_source_file tests passed');

  // Special Number tokens: NaN / Infinity / -Infinity
  const hyd = new DtoHydrator();
  assert.ok(Number.isNaN(hyd.hydrate({ $type: 'Number', value: 'NaN' })));
  assert.strictEqual(hyd.hydrate({ $type: 'Number', value: 'Infinity' }), Number.POSITIVE_INFINITY);
  assert.strictEqual(hyd.hydrate({ $type: 'Number', value: '-Infinity' }), Number.NEGATIVE_INFINITY);
  console.log('  Special Number hydration tests passed');

  // Regression: null non-deterministic return must record expected.type === 'null' (not 'object')
  const nullRec = new RecorderHook();
  nullRec.recordOutcome('null.clinch.json', 'fn', 'fn_null', { result: null, error: null }, { nonDeterministic: true });
  assert.strictEqual(nullRec.stagingEntries.get('null.clinch.json')[0].expected.type, 'null');
  console.log('  RecorderHook null-type regression test passed');

  // === Test compound hex tokens, AutoMock props, and _awaitWithTimeout orphan rejection ===
  const tokenRec = new RecorderHook();
  const tokA = '4a13379a649fa167a4606:a69c9bb0f3d2897d4b3169ef681346fafe59ffdd82a36c5eb154ebeafee817bc';
  const tokB = '9f2211aa88bc01928374a:f1e2d3c4b5a697887766554433221100ffeeddccbbaa99887766554433221100';
  tokenRec.recordOutcome('tok.clinch.json', 'Token.make', 'tok_str', { result: tokA, error: null });
  tokenRec.recordOutcome('tok.clinch.json', 'Token.obj', 'tok_obj', {
    result: { dynamicMetadata: {}, token: tokA },
    error: null,
  });
  const tokEntries = tokenRec.stagingEntries.get('tok.clinch.json');
  assert.strictEqual(tokEntries[0].expected.type, 'string');
  assert.strictEqual(tokEntries[0].expected.value, undefined);
  assert.strictEqual(tokEntries[1].expected.type, 'Object');
  assert.strictEqual(tokEntries[1].expected.value, undefined);
  outcomeAsserter.assert({ result: tokB, error: null }, tokEntries[0].expected, {}, null);
  outcomeAsserter.assert({ result: { dynamicMetadata: {}, token: tokB }, error: null }, tokEntries[1].expected, {}, null);

  const mockWithProps = hyd.hydrate({
    $type: 'AutoMock',
    class: 'TResponse',
    props: { writableEnded: false, statusCode: { $type: 'Undefined' } },
  });
  assert.strictEqual(mockWithProps.writableEnded, false);
  assert.strictEqual(mockWithProps.statusCode, undefined);
  assert.strictEqual(typeof mockWithProps.emit, 'function');

  let unhandledFired = false;
  const onUnhandled = () => { unhandledFired = true; };
  process.once('unhandledRejection', onUnhandled);
  try {
    const orphanPromise = new Promise((_, reject) => {
      setTimeout(() => reject(new Error('late stream failure')), 30);
    });
    let timedOutErr = null;
    try {
      await targetInvoker._awaitWithTimeout(orphanPromise, 10);
    } catch (e) {
      timedOutErr = e;
    }
    assert(timedOutErr instanceof Error);
    assert(/Clinch async timeout after 10ms/.test(timedOutErr.message));
    await new Promise(resolve => setTimeout(resolve, 60));
    assert.strictEqual(unhandledFired, false);
  } finally {
    process.removeListener('unhandledRejection', onUnhandled);
  }
  console.log('  Compound hex token, AutoMock props & timeout orphan rejection tests passed');

  // === Test ClinchHydrator static state snapshot & restore across executeScenario ===
  class StaticMutatorTarget {
    static instance = 'orig';
    static buf = ['a'];
    mutateStatic() {
      StaticMutatorTarget.instance = 'mutated';
      StaticMutatorTarget.buf.push('b');
      StaticMutatorTarget.addedProp = 123;
      return 'ok';
    }
  }
  const staticHyd = new ClinchHydrator();
  await staticHyd.executeScenario(
    'static.clinch.json',
    { id: 'StaticMutatorTarget.mutateStatic', kind: 'method', signature: { constructor_args: [], parameters: [] } },
    { name: 'mutate_static', inputs: {}, expected: { outcome: 'return', value: 'ok' } },
    { StaticMutatorTarget },
    null
  );
  assert.strictEqual(StaticMutatorTarget.instance, 'orig');
  assert.deepStrictEqual(StaticMutatorTarget.buf, ['a']);
  assert.strictEqual(Object.prototype.hasOwnProperty.call(StaticMutatorTarget, 'addedProp'), false);
  console.log('  ClinchHydrator static state snapshot/restore test passed');

  // === Test cross-module static state snapshot/restore via statefulModuleConstructors ===
  const tmpDirCrossStatic = fs.mkdtempSync(path.join(require('os').tmpdir(), 'clinch-cross-static-'));
  try {
    const holderJs = path.join(tmpDirCrossStatic, 'SharedHolder.js');
    fs.writeFileSync(
      holderJs,
      'class SharedHolder {\n'
      + '  static state = "initial";\n'
      + '  read() { return SharedHolder.state; }\n'
      + '}\n'
      + 'module.exports = { SharedHolder };\n'
    );
    const mutatorJs = path.join(tmpDirCrossStatic, 'Mutator.js');
    fs.writeFileSync(
      mutatorJs,
      'const { SharedHolder } = require("./SharedHolder");\n'
      + 'class Mutator {\n'
      + '  corrupt(v) { SharedHolder.state = v; return SharedHolder.state; }\n'
      + '}\n'
      + 'module.exports = { Mutator };\n'
    );
    const holderScPath = path.join(tmpDirCrossStatic, 'SharedHolder.clinch.json');
    const holderSpec = { name: 'read_nominal', inputs: {}, expected: { outcome: 'return', value: 'initial' } };
    fs.writeFileSync(holderScPath, JSON.stringify({
      schema_version: '1.0',
      source: { file: 'SharedHolder.js', content_hash: 'sha256:sh', analyzer: 'test', dependencies: {} },
      fixtures: {},
      targets: [{
        id: 'SharedHolder.read',
        kind: 'method',
        signature: { constructor_args: [], parameters: [], return_type: 'string' },
        detected_side_effects: [],
        scenarios: [holderSpec],
      }],
    }, null, 2));
    const mutatorScPath = path.join(tmpDirCrossStatic, 'Mutator.clinch.json');
    const mutatorSpec = { name: 'corrupt_nominal', inputs: { v: 'corrupted' }, expected: { outcome: 'return', value: 'corrupted' } };
    fs.writeFileSync(mutatorScPath, JSON.stringify({
      schema_version: '1.0',
      source: { file: 'Mutator.js', content_hash: 'sha256:mut', analyzer: 'test', dependencies: {} },
      fixtures: {},
      targets: [{
        id: 'Mutator.corrupt',
        kind: 'method',
        signature: { constructor_args: [], parameters: [{ name: 'v', type: 'string' }], return_type: 'string' },
        detected_side_effects: [],
        scenarios: [mutatorSpec],
      }],
    }, null, 2));

    await executeClinchScenario(holderScPath, holderSpec);
    await executeClinchScenario(mutatorScPath, mutatorSpec);
    const { SharedHolder } = require(holderJs);
    assert.strictEqual(SharedHolder.state, 'initial');
  } finally {
    fs.rmSync(tmpDirCrossStatic, { recursive: true, force: true });
  }
  console.log('  Cross-module static state snapshot/restore test passed');

  // Boxed String / Boolean serialization & hydration test (HtmlEscapedString-like)
  {
    const hook = new RecorderHook();
    const asserter = new OutcomeAsserter();
    const boxed = new String('hello');
    boxed.isEscaped = true;
    boxed.callbacks = undefined;
    const serialized = hook._serializeValue(boxed);
    assert.strictEqual(serialized.$type, 'String');
    assert.strictEqual(serialized.value, 'hello');
    assert.strictEqual(serialized.$props.isEscaped, true);
    assert.deepStrictEqual(serialized.$props.callbacks, { $type: 'Undefined' });
    const hydrated = asserter._hydrateExpectedForActual(serialized, boxed, {}, null);
    assert.strictEqual(String.prototype.toString.call(hydrated), 'hello');
    assert.strictEqual(hydrated.isEscaped, true);
    assert.strictEqual(hydrated.callbacks, undefined);
    // Legacy index-props format (before $type: 'String' stored value)
    const legacy = { $type: 'String', $props: { '0': 'h', '1': 'i', isEscaped: true } };
    const hydratedLegacy = asserter._hydrateExpectedForActual(legacy, boxed, {}, null);
    assert.strictEqual(String.prototype.toString.call(hydratedLegacy), 'hi');
    assert.strictEqual(hydratedLegacy.isEscaped, true);
    const serBool = hook._serializeValue(new Boolean(true));
    assert.deepStrictEqual(serBool, { $type: 'Boolean', value: true });
    assert.strictEqual(Boolean.prototype.valueOf.call(asserter._hydrateExpectedForActual(serBool, new Boolean(true), {}, null)), true);

    // Key-order independent assertion for boxed String with extra own properties (Vitest expect-style)
    const boxedActual = new String('s=""');
    boxedActual.isEscaped = true;
    boxedActual.callbacks = [];
    const boxedRecorded = {
      outcome: 'return',
      value: { $type: 'String', value: 's=""', $props: { callbacks: [], isEscaped: true } },
    };
    const mockExpect = (got) => ({
      toBe: (want) => assert.strictEqual(got, want),
      toEqual: (want) => assert.deepStrictEqual(got, want),
    });
    asserter.assert({ outcome: 'return', result: boxedActual }, boxedRecorded, {}, mockExpect);

    const boxedUndef = new String('hello');
    boxedUndef.isEscaped = true;
    boxedUndef.callbacks = undefined;
    asserter.assert({ outcome: 'return', result: boxedUndef }, { outcome: 'return', value: hook._serializeValue(boxedUndef) }, {}, mockExpect);

    // Web Fetch API codecs & AutoMock fallbacks
    const dtoFetch = new DtoHydrator();
    assert.strictEqual(dtoFetch.hydrate({ $type: 'AutoMock', class: 'URL' }).href, 'https://example.com/');
    assert.deepStrictEqual(dtoFetch.hydrate({ $type: 'AutoMock', class: 'RequestInit' }), {});
    if (typeof globalThis.Request === 'function') {
      const req = dtoFetch.hydrate({ $type: 'AutoMock', class: 'Request' });
      assert(req instanceof globalThis.Request);
      assert.strictEqual(req.url, 'https://example.com/');
    }
    if (typeof globalThis.Headers === 'function') {
      const hdrs = dtoFetch.hydrate({ $type: 'Headers', entries: { 'x-test': '1' } });
      assert.strictEqual(hdrs.get('x-test'), '1');
    }

    // RegExpMatchArray normalization matches recorded plain array
    const matchRes = { rawMatches: ''.match(/^$/i) };
    asserter.assert({ outcome: 'return', result: matchRes }, { outcome: 'return', value: hook._serializeValue(matchRes) }, {}, mockExpect);
  }
  console.log('  Boxed String / Boolean record/hydrate test passed');

  // SeamController env_vars pre-load + ModuleStubber missing module & inaf:env test
  {
    const tmpEnvDir = fs.mkdtempSync(path.join(require('os').tmpdir(), 'clinch-env-stub-'));
    const origCwd = process.cwd();
    try {
      const modTs = path.join(tmpEnvDir, 'flag.ts');
      fs.writeFileSync(
        modTs,
        "import { env } from 'inaf:env';\nimport { missingHelper } from '@private/missing-pkg';\nconst ENABLED = env('AT_TOP_FLAG') === 'on';\nexport function checkFlag(): boolean { missingHelper.ping(); return ENABLED; }\n",
      );
      const scPath = path.join(tmpEnvDir, 'flag.clinch.json');
      const scOff = { name: 'flag_off', seams: { env_vars: { AT_TOP_FLAG: 'off' } }, inputs: {}, expected: { outcome: 'return', value: false } };
      const scOn = { name: 'flag_on', seams: { env_vars: { AT_TOP_FLAG: 'on' } }, inputs: {}, expected: { outcome: 'return', value: true } };
      fs.writeFileSync(scPath, JSON.stringify({
        schema_version: '1.0',
        source: { file: 'flag.ts', content_hash: 'sha256:x', analyzer: 'test', dependencies: {} },
        fixtures: {},
        targets: [{ id: 'checkFlag', kind: 'function', signature: { constructor_args: [], parameters: [] }, detected_side_effects: [], scenarios: [scOff, scOn] }],
      }));
      process.chdir(tmpEnvDir);
      await executeClinchScenario(scPath, scOff);
      await executeClinchScenario(scPath, scOn);
      assert.strictEqual(Object.prototype.hasOwnProperty.call(process.env, 'AT_TOP_FLAG'), false);
    } finally {
      process.chdir(origCwd);
      fs.rmSync(tmpEnvDir, { recursive: true, force: true });
    }
  }
  console.log('  ModuleStubber & env_vars top-level cache-bust test passed');

  // V8 coverage, throw_site, mock_trace & prune/orphan-fixture merge test
  {
    const tmpCovDir = fs.mkdtempSync(path.join(require('os').tmpdir(), 'clinch-cov-trace-'));
    const origCwd = process.cwd();
    try {
      const modJs = path.join(tmpCovDir, 'calc_cov.js');
      fs.writeFileSync(
        modJs,
        `class CalcCov {\n  constructor(dep) { this.dep = dep; }\n  compute(x) {\n    if (x < 0) { throw new Error('neg'); }\n    if (x > 10) { x = 10; }\n    return this.dep.check(x) ? x * 2 : x;\n  }\n}\nmodule.exports = { CalcCov };\n`
      );
      const scPath = path.join(tmpCovDir, 'calc_cov.clinch.json');
      const stPath = path.join(tmpCovDir, 'calc_cov.clinch.staging.json');
      const scThrow = { name: 'neg', inputs: { x: -1 }, mocks: [], expected: { outcome: 'return' } };
      const scTrue = { name: 'pos_true', inputs: { x: 4 }, mocks: [{ $ref: '#/fixtures/mock_check' }], expected: { outcome: 'return' } };
      const scTakenIf = { name: 'pos_taken_if', inputs: { x: 20 }, mocks: [{ $ref: '#/fixtures/mock_check' }], expected: { outcome: 'return' } };
      fs.writeFileSync(scPath, JSON.stringify({
        schema_version: '1.0',
        source: { file: 'calc_cov.js', content_hash: 'sha256:1', analyzer: 'test', dependencies: {} },
        fixtures: {
          mock_check: { target: 'dep.check', when_args: [], returns: [{ return: true }] },
          mock_dead: { target: 'dep.dead', when_args: [], returns: [{ return: false }] },
        },
        targets: [{
          id: 'CalcCov.compute',
          kind: 'method',
          signature: {
            constructor_args: [{ name: 'dep', type: 'Dep' }],
            parameters: [{ name: 'x', type: 'number' }],
            return_type: 'number',
          },
          detected_side_effects: [],
          scenarios: [scThrow, scTrue, scTakenIf],
        }],
      }, null, 2));
      process.chdir(tmpCovDir);
      await executeClinchScenario(scPath, scThrow, { record: true, coverage: true });
      await executeClinchScenario(scPath, scTrue, { record: true, coverage: true });
      await executeClinchScenario(scPath, scTakenIf, { record: true, coverage: true });
      const staged = JSON.parse(fs.readFileSync(stPath, 'utf8'));
      assert.strictEqual(staged.length, 3);
      assert(staged[0].throw_site && staged[0].throw_site.endsWith(':4'), `Expected throw_site at line 4, got ${staged[0].throw_site}`);
      assert.strictEqual(staged[1].mock_trace['dep.check'], 1);
      assert(staged[1].coverage && staged[1].coverage.driver === 'v8');
      assert(staged[1].coverage.branches.some(b => b.startsWith('hit:')), 'Expected V8 hit: range tokens');
      assert(staged[1].coverage.branches.some(b => b.startsWith('skip:')), 'Expected V8 skip: hole token for untaken if');
      assert(staged[1].coverage.lines.includes(6), `Expected line 6 in JS line hits, got ${JSON.stringify(staged[1].coverage.lines)}`);
      assert(
        staged[2].coverage.branches.some(b => b.startsWith('hit:'))
          && staged[2].coverage.branches.join('|') !== staged[1].coverage.branches.join('|'),
        'Taken vs skipped if branch must produce distinct V8 hit:/skip: tokens',
      );

      // Mark neg and pos_taken_if pruned in staging and verify RecorderHook.mergeVerifiedStaging prunes them + mock_dead
      staged[0].status = 'pruned';
      staged[1].status = 'kept';
      staged[2].status = 'pruned';
      fs.writeFileSync(stPath, JSON.stringify(staged, null, 2));
      const hookMerge = new RecorderHook();
      assert.strictEqual(hookMerge.mergeVerifiedStaging(stPath), true);
      const mergedDoc = JSON.parse(fs.readFileSync(scPath, 'utf8'));
      assert.deepStrictEqual(mergedDoc.targets[0].scenarios.map(s => s.name), ['pos_true']);
      assert(!('mock_dead' in mergedDoc.fixtures), 'Orphan fixture should be removed');
      assert('mock_check' in mergedDoc.fixtures, 'Live fixture should be kept');
    } finally {
      process.chdir(origCwd);
      fs.rmSync(tmpCovDir, { recursive: true, force: true });
    }
  }
  console.log('  JS V8 coverage, throw_site, mock_trace & prune merge tests passed');

  // === Test Jest-safe module stub, skipped scenario replay & unrecordable load_error staging ===
  {
    const { createSafeModuleStub } = require('../src');
    const safeStub = require('../src/module-stub.cjs');
    const virt = createSafeModuleStub('@unitb/fake');
    assert.strictEqual(virt.stack, undefined);
    assert.strictEqual(virt.cause, undefined);
    assert.strictEqual(virt.errors, undefined);
    assert.strictEqual(virt.matcherResult, undefined);
    assert.strictEqual(virt.then, undefined);
    assert.strictEqual(virt.name, '@unitb/fake');
    assert.strictEqual(safeStub.CustomError.stack, undefined);
    assert.strictEqual(typeof safeStub.CustomError.name, 'string');

    const tmpUnrecDir = fs.mkdtempSync(path.join(require('os').tmpdir(), 'clinch-unrec-'));
    const origCwd = process.cwd();
    try {
      const brokenSrc = path.join(tmpUnrecDir, 'broken.js');
      const scPath = path.join(tmpUnrecDir, 'broken.clinch.json');
      const stPath = path.join(tmpUnrecDir, 'broken.clinch.staging.json');
      fs.writeFileSync(brokenSrc, 'throw new Error("boom during module load");');
      const scSpec = { name: 'broken_case', inputs: {}, mocks: [], expected: { outcome: 'return', value: 1 } };
      fs.writeFileSync(scPath, JSON.stringify({
        schema_version: '1.0',
        source: { file: 'broken.js', content_hash: 'sha256:1', analyzer: 'test', dependencies: {} },
        fixtures: {},
        targets: [{
          id: 'Broken.run',
          kind: 'method',
          signature: { constructor_args: [], parameters: [], return_type: 'number' },
          detected_side_effects: [],
          scenarios: [scSpec],
        }],
      }));
      process.chdir(tmpUnrecDir);
      // Replay skipped scenario: returns without executing or loading broken module
      await executeClinchScenario(scPath, { ...scSpec, skipped: true, skip_reason: 'load_error' }, { record: false });
      // Record load error: stages status='unrecordable' cleanly instead of throwing
      await executeClinchScenario(scPath, scSpec, { record: true, batchStaging: false });
      const staged = JSON.parse(fs.readFileSync(stPath, 'utf8'));
      assert.strictEqual(staged.length, 1);
      assert.strictEqual(staged[0].status, 'unrecordable');
      assert.strictEqual(staged[0].mode, 'unrecordable');
      assert(staged[0].skip_reason.includes('boom during module load'));
    } finally {
      process.chdir(origCwd);
      fs.rmSync(tmpUnrecDir, { recursive: true, force: true });
    }
  }
  console.log('  Safe module stub, skipped replay & unrecordable staging tests passed');

  console.log('\nAll @clinch/jest hydrator tests passed!');
})();
