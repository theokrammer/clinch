const fs = require('fs');
const path = require('path');
const { pathToFileURL, fileURLToPath } = require('url');
const { Loader } = require('./Loader');
const { DtoHydrator } = require('./DtoHydrator');
const { MockBinder } = require('./MockBinder');
const { TargetInvoker } = require('./TargetInvoker');
const { OutcomeAsserter } = require('./OutcomeAsserter');
const { RecorderHook } = require('./RecorderHook');
const { SeamController } = require('./SeamController');
const { ModuleStubber, createSafeModuleStub } = require('./ModuleStubber');

class V8CoverageCollector {
  constructor() {
    this.session = null;
    this.enabled = false;
    this.failed = false;
    this.needsReset = true;
    this.lineTableCache = new Map();
  }

  markDirty() {
    this.needsReset = true;
  }

  _post(method, params = {}) {
    return new Promise((resolve, reject) => {
      try {
        this.session.post(method, params, (err, res) => {
          if (err) reject(err);
          else resolve(res);
        });
      } catch (e) {
        reject(e);
      }
    });
  }

  async ensureStarted() {
    if (this.enabled) return true;
    if (this.failed) return false;
    try {
      const inspector = require('node:inspector');
      this.session = new inspector.Session();
      this.session.connect();
      await this._post('Profiler.enable');
      await this._post('Profiler.startPreciseCoverage', { callCount: true, detailed: true });
      this.enabled = true;
      this.needsReset = true;
      return true;
    } catch (_) {
      this.failed = true;
      return false;
    }
  }

  async resetDelta() {
    if (!this.enabled || !this.needsReset) return;
    try {
      await this._post('Profiler.takePreciseCoverage');
      this.needsReset = false;
    } catch (_) {
    }
  }

  _normalizeScriptUrl(rawUrl) {
    if (!rawUrl || typeof rawUrl !== 'string') return '';
    let u = rawUrl.split('?')[0].split('#')[0];
    if (u.startsWith('file://')) {
      try {
        u = fileURLToPath(u);
      } catch (_) {
        u = u.slice('file://'.length);
      }
    }
    if (u.startsWith('/@fs/')) {
      u = u.slice('/@fs'.length);
    }
    return u.replace(/\\/g, '/');
  }

  _getLineStarts(filePath) {
    if (this.lineTableCache.has(filePath)) {
      return this.lineTableCache.get(filePath);
    }
    try {
      const text = fs.readFileSync(filePath, 'utf8');
      const starts = [0];
      for (let i = 0; i < text.length; i++) {
        if (text.charCodeAt(i) === 10) {
          starts.push(i + 1);
        }
      }
      this.lineTableCache.set(filePath, starts);
      return starts;
    } catch (_) {
      this.lineTableCache.set(filePath, null);
      return null;
    }
  }

  _offsetToLine(starts, offset) {
    let lo = 0;
    let hi = starts.length - 1;
    while (lo <= hi) {
      const mid = (lo + hi) >> 1;
      if (starts[mid] <= offset) {
        lo = mid + 1;
      } else {
        hi = mid - 1;
      }
    }
    return hi + 1;
  }

  async collectForSource(absSourceFile, relSourceFile) {
    if (!this.enabled) return null;
    let res;
    try {
      res = await this._post('Profiler.takePreciseCoverage');
      this.needsReset = false;
    } catch (_) {
      return null;
    }
    const normAbs = absSourceFile ? absSourceFile.replace(/\\/g, '/') : '';
    const normRel = relSourceFile ? relSourceFile.replace(/\\/g, '/').replace(/^\.\//, '') : '';
    const targetBase = path.basename(normAbs || normRel);
    const isPlainJs = /\.(?:[mc]?js)$/i.test(normAbs || normRel);
    const lineStarts = isPlainJs && normAbs ? this._getLineStarts(normAbs) : null;

    const branchSet = new Set();
    const lineSet = new Set();
    for (const script of (res && res.result) || []) {
      if (!script.url || (targetBase && !script.url.includes(targetBase))) continue;
      const sUrl = this._normalizeScriptUrl(script.url);
      if (!sUrl) continue;
      const matches = (normAbs && sUrl === normAbs)
        || (normRel && (sUrl.endsWith('/' + normRel) || sUrl === normRel));
      if (!matches) continue;
      for (const fn of script.functions || []) {
        if (!fn.ranges || fn.ranges.length === 0 || fn.ranges[0].count === 0) continue;
        const ranges = fn.ranges.slice().sort((a, b) => a.startOffset - b.startOffset || b.endOffset - a.endOffset);
        const fnKey = `${ranges[0].startOffset}-${ranges[0].endOffset}`;
        const stack = [];
        const ptSet = new Set();
        for (const r of ranges) {
          ptSet.add(r.startOffset);
          ptSet.add(r.endOffset);
          while (stack.length > 0 && stack[stack.length - 1].endOffset <= r.startOffset) {
            stack.pop();
          }
          const parent = stack.length > 0 ? stack[stack.length - 1] : null;
          if (r.count === 0 && parent && parent.count > 0 && r.endOffset > r.startOffset) {
            branchSet.add(`skip:${fnKey}:${r.startOffset}:${r.endOffset}`);
          }
          stack.push(r);
        }
        const pts = Array.from(ptSet).sort((a, b) => a - b);
        let runStart = null;
        let runEnd = null;
        const flushRun = () => {
          if (runStart === null || runEnd === null || runEnd <= runStart) {
            runStart = null;
            runEnd = null;
            return;
          }
          branchSet.add(`hit:${fnKey}:${runStart}:${runEnd}`);
          if (lineStarts) {
            const startLine = this._offsetToLine(lineStarts, runStart);
            const endLine = this._offsetToLine(lineStarts, Math.max(runStart, runEnd - 1));
            for (let ln = startLine; ln <= endLine; ln++) {
              lineSet.add(ln);
            }
          }
          runStart = null;
          runEnd = null;
        };
        for (let i = 0; i + 1 < pts.length; i++) {
          const a = pts[i];
          const b = pts[i + 1];
          if (a >= b) continue;
          let innermost = null;
          for (let j = ranges.length - 1; j >= 0; j--) {
            const r = ranges[j];
            if (r.startOffset <= a && r.endOffset >= b) {
              innermost = r;
              break;
            }
          }
          if (innermost && innermost.count > 0) {
            if (runStart === null) {
              runStart = a;
              runEnd = b;
            } else if (runEnd === a) {
              runEnd = b;
            } else {
              flushRun();
              runStart = a;
              runEnd = b;
            }
          } else {
            flushRun();
          }
        }
        flushRun();
      }
    }
    const branches = Array.from(branchSet).sort();
    const lines = Array.from(lineSet).sort((a, b) => a - b);
    return { driver: 'v8', lines, branches };
  }
}

const v8Collector = new V8CoverageCollector();
const sharedRecorderHook = new RecorderHook();
let lastBatchedScenarioPath = null;
let exitHookRegistered = false;

function flushAllRecordings() {
  return sharedRecorderHook.flush();
}

/**
 * ClinchHydrator: main entry-point for @clinch/jest.
 *
 * Usage in a test file (Jest or Vitest):
 *
 *   const { createClinchSuite } = require('@clinch/jest');
 *   const { OrderService } = require('../src/OrderService');
 *
 *   createClinchSuite('src/OrderService.clinch.json', {
 *     OrderService,
 *     PaymentGateway: class PaymentGateway {},
 *   });
 */
class ClinchHydrator {
  constructor(recorderHook = null) {
    this.loader = new Loader();
    this.dtoHydrator = new DtoHydrator();
    this.mockBinder = new MockBinder(this.dtoHydrator);
    this.dtoHydrator.setMockBinder(this.mockBinder);
    this.targetInvoker = new TargetInvoker(this.dtoHydrator);
    this.outcomeAsserter = new OutcomeAsserter(this.dtoHydrator);
    this.recorderHook = recorderHook || new RecorderHook();
  }

  /**
   * Execute a single scenario.
   * @param {string} scenarioFilePath
   * @param {object} targetDef - { id, kind, signature }
   * @param {object} scenarioSpec - { name, inputs, mocks, expected }
   * @param {object} classRegistry
   * @param {function} expect - Jest/Vitest expect
   * @param {{ record?: boolean }} options
   */
  async executeScenario(scenarioFilePath, targetDef, scenarioSpec, classRegistry, expect, options = {}) {
    const mocks = scenarioSpec.mocks || [];
    const ctorArgs = targetDef.signature.constructor_args || [];

    // Build mock instances & constructor_overrides keyed by constructor parameter name
    const capturedEvents = [];
    const mockTrace = {};
    const mockInstances = {};
    const ctorOverrides = scenarioSpec.constructor_overrides || {};
    const primitiveTypes = new Set(['string', 'number', 'boolean', 'any', 'unknown', 'object', 'void', 'null', 'undefined']);
    // Invoke target inside active runtime seams (hydrating constructor args inside try/catch so constructor errors are captured)
    const staticSnapshots = this._captureStaticState(classRegistry);
    const seams = scenarioSpec.seams || {};
    const restoreSeams = SeamController.apply(seams);
    const wantCoverage = Boolean(options.record) && (Boolean(options.coverage) || process.env.CLINCH_COVERAGE === '1');
    if (wantCoverage) {
      await v8Collector.ensureStarted();
      await v8Collector.resetDelta();
    }
    let outcome;
    let capturedCoverage = null;
    try {
      for (const param of ctorArgs) {
        if (Object.prototype.hasOwnProperty.call(ctorOverrides, param.name)) {
          mockInstances[param.name] = this.dtoHydrator.hydrate(ctorOverrides[param.name], classRegistry);
          continue;
        }

        const matchingMocks = mocks.filter(m => {
          const target = m.target || '';
          return target.startsWith(param.name + '.');
        });

        const paramType = (param.type || param.param_type || '').trim();
        const needsAutoMock = matchingMocks.length === 0
          && (param.default_value === null || param.default_value === undefined)
          && paramType !== ''
          && !primitiveTypes.has(paramType.toLowerCase());

        if (matchingMocks.length > 0 || needsAutoMock) {
          const { mock, verify } = this.mockBinder.createMock(matchingMocks, classRegistry, {
            recursive: true,
            eventSink: capturedEvents,
            traceSink: mockTrace,
          });
          mockInstances[param.name] = mock;
          // Store verifier for post-invocation
          mockInstances[`__verify_${param.name}`] = verify;
        }
      }

      outcome = await this.targetInvoker.invoke(targetDef, scenarioSpec, mockInstances, classRegistry, {
        eventSink: capturedEvents,
      });
    } catch (invokeErr) {
      outcome = { result: null, error: invokeErr, events: capturedEvents };
    } finally {
      if (wantCoverage) {
        capturedCoverage = await v8Collector.collectForSource(options.absSourceFile || '', options.relSourceFile || '');
      }
      restoreSeams();
      this._restoreStaticState(staticSnapshots);
    }

    // Record mode: stage the outcome and skip placeholder assertions
    if (options.record) {
      const effects = targetDef.detected_side_effects || [];
      const hasRng = effects.some(e => e.type === 'rng' || e.effect_type === 'rng');
      const hasUnseededClock = effects.some(e => (e.type === 'clock_read' || e.effect_type === 'clock_read') && !seams.clock_iso);
      const nonDeterministic = hasRng || hasUnseededClock
        || (Array.isArray(scenarioSpec.invoke_returned_args) && /random|alphabet|nanoid/i.test(targetDef.id || ''));
      const throwSite = outcome.error
        ? this.recorderHook.extractThrowSite(outcome.error, options.relSourceFile || '')
        : null;
      this.recorderHook.recordOutcome(scenarioFilePath, targetDef.id, scenarioSpec.name, outcome, {
        nonDeterministic,
        coverage: capturedCoverage,
        throwSite,
        mockTrace,
      });
      return;
    }

    // Assert expected
    if (scenarioSpec.expected) {
      this.outcomeAsserter.assert(outcome, scenarioSpec.expected, classRegistry, expect);
    }

    // Verify mock call counts
    for (const param of ctorArgs) {
      const verifier = mockInstances[`__verify_${param.name}`];
      if (verifier) {
        verifier();
      }
    }
  }

  /**
   * Flush recorded staging data.
   * @returns {string[]} Staging files written
   */
  flushRecordings() {
    return this.recorderHook.flush();
  }

  /**
   * Capture writable static properties on constructors in classRegistry so
   * mutating static calls (e.g. Logger.overrideLogger) don't leak across tests.
   */
  _captureStaticState(classRegistry) {
    const skipKeys = STATIC_SKIP_KEYS;
    const seenCtors = new Set();
    const snapshots = [];
    const candidates = [];
    if (classRegistry && typeof classRegistry === 'object') {
      candidates.push(...Object.values(classRegistry));
    }
    for (const ctor of statefulModuleConstructors) {
      candidates.push(ctor);
    }
    for (const val of candidates) {
      if (typeof val !== 'function' || seenCtors.has(val)) {
        continue;
      }
      seenCtors.add(val);
      let initialKeys;
      try {
        initialKeys = new Set(Reflect.ownKeys(val));
      } catch (_) {
        continue;
      }
      const props = [];
      for (const key of initialKeys) {
        if (typeof key === 'string' && skipKeys.has(key)) {
          continue;
        }
        try {
          const desc = Object.getOwnPropertyDescriptor(val, key);
          if (!desc || !desc.writable || !('value' in desc)) {
            continue;
          }
          const isArray = Array.isArray(desc.value);
          props.push({
            key,
            isArray,
            value: isArray ? [...desc.value] : desc.value,
          });
        } catch (_) {
        }
      }
      snapshots.push({ ctor: val, initialKeys, props });
    }
    return snapshots;
  }

  _restoreStaticState(snapshots) {
    for (const snap of snapshots) {
      const { ctor, initialKeys, props } = snap;
      try {
        for (const key of Reflect.ownKeys(ctor)) {
          if (!initialKeys.has(key)) {
            try {
              const desc = Object.getOwnPropertyDescriptor(ctor, key);
              if (desc && desc.configurable) {
                delete ctor[key];
              }
            } catch (_) {
            }
          }
        }
      } catch (_) {
      }
      for (const entry of props) {
        try {
          ctor[entry.key] = entry.isArray ? [...entry.value] : entry.value;
        } catch (_) {
        }
      }
    }
  }
}

/**
 * Create a test.each-style suite from an clinch scenario file.
 * Compatible with both Jest and Vitest.
 *
 * @param {string} scenarioFilePath - Path to .clinch.json
 * @param {object} classRegistry - Map of class names to constructors
 * @param {object} options - { record?: boolean }
 */
function createClinchSuite(scenarioFilePath, classRegistry, options = {}) {
  const hydrator = new ClinchHydrator();
  const doc = hydrator.loader.loadScenarioFile(scenarioFilePath);

  // Build test.each data
  const testCases = [];
  for (const target of doc.targets || []) {
    for (const scenario of target.scenarios || []) {
      testCases.push({
        name: `${target.id} :: ${scenario.name}`,
        targetDef: target,
        scenarioSpec: scenario,
      });
    }
  }

  if (testCases.length === 0) {
    return;
  }

  // Use global `describe` and `test` (or `it`) from Jest/Vitest
  const describeFn = typeof describe === 'function' ? describe : (name, fn) => fn();
  const testFn = typeof test === 'function' ? test : typeof it === 'function' ? it : (name, fn) => fn();
  const expectFn = typeof expect === 'function' ? expect : null;

  describeFn(`clinch: ${scenarioFilePath}`, () => {
    for (const tc of testCases) {
      testFn(tc.name, async () => {
        await hydrator.executeScenario(
          scenarioFilePath,
          tc.targetDef,
          tc.scenarioSpec,
          classRegistry,
          expectFn,
          options
        );
      });
    }

    if (options.record) {
      // After all tests, flush recordings
      const afterFn = typeof afterAll === 'function' ? afterAll : (fn) => fn();
      afterFn(() => {
        hydrator.flushRecordings();
      });
    }
  });
}

const docCache = new Map();
const moduleCache = new Map();
const statefulModuleConstructors = new Set();
const STATIC_SKIP_KEYS = new Set(['length', 'name', 'prototype', 'arguments', 'caller']);

function registerModuleConstructors(mod) {
  if (!mod || (typeof mod !== 'object' && typeof mod !== 'function')) return;
  const candidates = typeof mod === 'function' ? [mod] : Object.values(mod);
  for (const val of candidates) {
    if (typeof val !== 'function' || statefulModuleConstructors.has(val)) continue;
    try {
      for (const key of Reflect.ownKeys(val)) {
        if (typeof key === 'string' && STATIC_SKIP_KEYS.has(key)) continue;
        const desc = Object.getOwnPropertyDescriptor(val, key);
        if (desc && desc.writable && 'value' in desc && typeof desc.value !== 'function') {
          statefulModuleConstructors.add(val);
          break;
        }
      }
    } catch (_) {
    }
  }
}

/**
 * Execute a single scenario from a scenario file and specification object.
 * Designed for programmatic invocation and test.each runner bridges (Vitest/Jest).
 *
 * @param {string} scenarioFilePath - Path to .clinch.json
 * @param {object} scenarioSpec - The scenario definition object (name, inputs, expected, etc.)
 * @param {object} [options] - Optional settings: { expect, classRegistry, record, loadModule, targetId }
 */
async function executeClinchScenario(scenarioFilePath, scenarioSpec, options = {}) {
  const record = options.record !== undefined ? options.record : Boolean(process.env.CLINCH_RECORD);
  if (!record && scenarioSpec && scenarioSpec.skipped) {
    return;
  }
  const batchStaging = options.batchStaging !== undefined
    ? Boolean(options.batchStaging)
    : process.env.CLINCH_BATCH_STAGING === '1';
  const resolvedPath = path.resolve(scenarioFilePath);
  if (batchStaging) {
    if (lastBatchedScenarioPath && lastBatchedScenarioPath !== resolvedPath) {
      sharedRecorderHook.flush();
    }
    lastBatchedScenarioPath = resolvedPath;
    if (!exitHookRegistered) {
      exitHookRegistered = true;
      process.once('beforeExit', flushAllRecordings);
      process.once('exit', flushAllRecordings);
    }
  }
  const hydrator = new ClinchHydrator(batchStaging ? sharedRecorderHook : null);
  let doc = docCache.get(resolvedPath);
  if (!doc) {
    doc = hydrator.loader.loadScenarioFile(resolvedPath);
    docCache.set(resolvedPath, doc);
  }

  // Find matching target definition for this scenario
  const requestedTargetId = options.targetId || scenarioSpec.$target_id || null;
  let matchedTarget = null;
  let matchedScenario = null;
  for (const target of doc.targets || []) {
    if (requestedTargetId && target.id !== requestedTargetId) {
      continue;
    }
    for (const sc of target.scenarios || []) {
      if (sc.name === scenarioSpec.name) {
        matchedTarget = target;
        matchedScenario = sc;
        break;
      }
    }
    if (matchedTarget) break;
  }

  if (!matchedTarget && doc.targets && doc.targets.length === 1) {
    matchedTarget = doc.targets[0];
  }

  if (!matchedTarget) {
    throw new Error(`Target not found for scenario "${scenarioSpec.name}" in ${scenarioFilePath}`);
  }

  const classRegistry = Object.assign({}, options.classRegistry || {});
  ModuleStubber.install({
    projectRoot: process.cwd(),
    registerTs: typeof options.loadModule !== 'function' && !process.env.JEST_WORKER_ID && !process.env.VITEST,
  });
  const preEnv = scenarioSpec.seams && scenarioSpec.seams.env_vars && typeof scenarioSpec.seams.env_vars === 'object'
    ? scenarioSpec.seams.env_vars
    : null;
  const envKey = preEnv ? JSON.stringify(Object.entries(preEnv).sort(([a], [b]) => a.localeCompare(b))) : '';
  if (envKey !== (executeClinchScenario._lastEnvKey || '')) {
    if (envKey !== '' || executeClinchScenario._lastEnvKey) {
      moduleCache.clear();
      v8Collector.markDirty();
      if (require && require.cache) {
        const cwdPrefix = process.cwd() + path.sep;
        const nmSeg = `${path.sep}node_modules${path.sep}`;
        const hydratorDirPrefix = __dirname + path.sep;
        for (const cachedKey of Object.keys(require.cache)) {
          if (
            cachedKey.startsWith(cwdPrefix)
            && !cachedKey.includes(nmSeg)
            && !cachedKey.startsWith(hydratorDirPrefix)
          ) {
            delete require.cache[cachedKey];
          }
        }
      }
    }
    executeClinchScenario._lastEnvKey = envKey;
  }
  const restorePreLoadSeams = preEnv ? SeamController.apply({ env_vars: preEnv }) : () => {};

  try {
    // Pre-load any cross-file DTO $source_file dependencies referenced in inputs/overrides/mocks
  const sourceDeps = new Map();
  const collectSourceRefs = (val) => {
    if (!val || typeof val !== 'object') return;
    if (Array.isArray(val)) {
      for (const item of val) collectSourceRefs(item);
      return;
    }
    if (typeof val.$type === 'string' && typeof val.$source_file === 'string' && !classRegistry[val.$type]) {
      sourceDeps.set(val.$type, val.$source_file);
    }
    for (const v of Object.values(val)) collectSourceRefs(v);
  };
  collectSourceRefs(scenarioSpec.inputs);
  collectSourceRefs(scenarioSpec.mocks);
  collectSourceRefs(scenarioSpec.setup_calls);
  collectSourceRefs(scenarioSpec.constructor_overrides);
  collectSourceRefs(scenarioSpec.factory);
  collectSourceRefs(scenarioSpec.post_calls);
  if (
    typeof scenarioSpec.concrete_class === 'string'
    && typeof scenarioSpec.concrete_source_file === 'string'
    && !classRegistry[scenarioSpec.concrete_class]
  ) {
    sourceDeps.set(scenarioSpec.concrete_class, scenarioSpec.concrete_source_file);
  }

  for (const [depType, depFile] of sourceDeps.entries()) {
    const depCandidates = Array.from(new Set([
      path.resolve(process.cwd(), depFile),
      path.resolve(path.dirname(resolvedPath), depFile),
      path.resolve(process.cwd(), depFile.replace(/\.tsx?$/, '.js')),
    ]));
    for (const cand of depCandidates) {
      if (!fs.existsSync(cand)) continue;
      try {
        let depMod = moduleCache.get(cand);
        if (!depMod) {
          if (typeof options.loadModule === 'function') {
            depMod = await options.loadModule(cand);
          } else {
            try {
              depMod = require(cand);
            } catch (_) {
              depMod = await import(pathToFileURL(cand).href);
            }
          }
          if (depMod) {
            moduleCache.set(cand, depMod);
            v8Collector.markDirty();
            registerModuleConstructors(depMod);
          }
        }
        if (depMod && depMod[depType]) {
          classRegistry[depType] = depMod[depType];
          break;
        }
      } catch (_) {
      }
    }
  }

  const parts = matchedTarget.id.split('.');
  const className = parts[0];
  const concreteClassName = typeof scenarioSpec.concrete_class === 'string' ? scenarioSpec.concrete_class : null;

  if (!classRegistry[className] && typeof globalThis !== 'undefined' && globalThis[className]) {
    classRegistry[className] = globalThis[className];
  }
  if (concreteClassName && !classRegistry[concreteClassName] && typeof globalThis !== 'undefined' && globalThis[concreteClassName]) {
    classRegistry[concreteClassName] = globalThis[concreteClassName];
  }

  if ((!classRegistry[className] || (concreteClassName && !classRegistry[concreteClassName])) && doc.source && doc.source.file) {
    const candidates = Array.from(new Set([
      path.resolve(process.cwd(), doc.source.file),
      path.resolve(path.dirname(resolvedPath), doc.source.file),
      path.resolve(process.cwd(), doc.source.file.replace(/\.tsx?$/, '.js')),
    ]));
    let lastLoadError = null;
    for (const candidate of candidates) {
      if (!fs.existsSync(candidate)) {
        continue;
      }
      try {
        let mod = (!preEnv && moduleCache.get(candidate)) || null;
        if (!mod) {
          if (preEnv && require.cache && require.cache[candidate]) {
            delete require.cache[candidate];
          }
          if (typeof options.loadModule === 'function') {
            mod = await options.loadModule(candidate);
          } else {
            try {
              mod = require(candidate);
            } catch (reqErr) {
              const bust = preEnv ? `?clinch_env=${encodeURIComponent(envKey)}` : '';
              mod = await import(pathToFileURL(candidate).href + bust);
            }
          }
          if (mod) {
            moduleCache.set(candidate, mod);
            v8Collector.markDirty();
            registerModuleConstructors(mod);
          }
        }
        if (!mod) continue;
        if (!classRegistry[className]) {
          if (mod[className]) {
            classRegistry[className] = mod[className];
          } else if (typeof mod === 'function' && (mod.name === className || parts.length === 1)) {
            classRegistry[className] = mod;
          } else if (mod.default && (mod.default.name === className || typeof mod.default === 'function')) {
            classRegistry[className] = mod.default;
          }
        }
        if (concreteClassName && !classRegistry[concreteClassName] && mod[concreteClassName]) {
          classRegistry[concreteClassName] = mod[concreteClassName];
        }
        if (classRegistry[className] && (!concreteClassName || classRegistry[concreteClassName])) {
          break;
        }
      } catch (err) {
        lastLoadError = err;
      }
    }
    if (!classRegistry[className] && lastLoadError) {
      if (record) {
        const msg = lastLoadError && lastLoadError.message ? lastLoadError.message : String(lastLoadError);
        hydrator.recorderHook.recordUnrecordable(
          resolvedPath,
          matchedTarget.id,
          scenarioSpec.name,
          `load_error: ${msg}`
        );
        if (!batchStaging) {
          hydrator.flushRecordings();
        }
        return;
      }
      throw new Error(
        `Failed to load target "${className}" from ${doc.source.file}: ${lastLoadError.message}`
      );
    }
  }

  const expectFn = options.expect || (typeof expect === 'function' ? expect : null);
  const relSourceFile = (doc.source && doc.source.file) ? String(doc.source.file) : '';
  const absSourceFile = relSourceFile ? path.resolve(process.cwd(), relSourceFile) : '';

  const effectiveScenario = (scenarioSpec && Array.isArray(scenarioSpec.mocks) && scenarioSpec.mocks.some(m => m && m.$ref) && matchedScenario)
    ? { ...scenarioSpec, mocks: matchedScenario.mocks }
    : scenarioSpec;

  await hydrator.executeScenario(
    resolvedPath,
    matchedTarget,
    effectiveScenario,
    classRegistry,
    expectFn,
    {
      record,
      coverage: options.coverage,
      relSourceFile,
      absSourceFile,
    }
  );

  if (record && !batchStaging) {
    hydrator.flushRecordings();
  }
  } finally {
    restorePreLoadSeams();
  }
}

module.exports = {
  ClinchHydrator,
  createClinchSuite,
  executeClinchScenario,
  flushAllRecordings,
  Loader,
  DtoHydrator,
  MockBinder,
  TargetInvoker,
  OutcomeAsserter,
  RecorderHook,
  SeamController,
  ModuleStubber,
  createSafeModuleStub,
};
