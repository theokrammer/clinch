const fs = require('fs');
const path = require('path');
const { pathToFileURL } = require('url');
const { Loader } = require('./Loader');
const { DtoHydrator } = require('./DtoHydrator');
const { MockBinder } = require('./MockBinder');
const { TargetInvoker } = require('./TargetInvoker');
const { OutcomeAsserter } = require('./OutcomeAsserter');
const { RecorderHook } = require('./RecorderHook');
const { SeamController } = require('./SeamController');
const { ModuleStubber } = require('./ModuleStubber');

/**
 * AutotestHydrator: main entry-point for @autotest/jest.
 *
 * Usage in a test file (Jest or Vitest):
 *
 *   const { createAutotestSuite } = require('@autotest/jest');
 *   const { OrderService } = require('../src/OrderService');
 *
 *   createAutotestSuite('src/OrderService.autotest.json', {
 *     OrderService,
 *     PaymentGateway: class PaymentGateway {},
 *   });
 */
class AutotestHydrator {
  constructor() {
    this.loader = new Loader();
    this.dtoHydrator = new DtoHydrator();
    this.mockBinder = new MockBinder(this.dtoHydrator);
    this.dtoHydrator.setMockBinder(this.mockBinder);
    this.targetInvoker = new TargetInvoker(this.dtoHydrator);
    this.outcomeAsserter = new OutcomeAsserter(this.dtoHydrator);
    this.recorderHook = new RecorderHook();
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
    const mockInstances = {};
    const ctorOverrides = scenarioSpec.constructor_overrides || {};
    const primitiveTypes = new Set(['string', 'number', 'boolean', 'any', 'unknown', 'object', 'void', 'null', 'undefined']);
    // Invoke target inside active runtime seams (hydrating constructor args inside try/catch so constructor errors are captured)
    const staticSnapshots = this._captureStaticState(classRegistry);
    const seams = scenarioSpec.seams || {};
    const restoreSeams = SeamController.apply(seams);
    let outcome;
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
      this.recorderHook.recordOutcome(scenarioFilePath, targetDef.id, scenarioSpec.name, outcome, { nonDeterministic });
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
 * Create a test.each-style suite from an autotest scenario file.
 * Compatible with both Jest and Vitest.
 *
 * @param {string} scenarioFilePath - Path to .autotest.json
 * @param {object} classRegistry - Map of class names to constructors
 * @param {object} options - { record?: boolean }
 */
function createAutotestSuite(scenarioFilePath, classRegistry, options = {}) {
  const hydrator = new AutotestHydrator();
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

  describeFn(`autotest: ${scenarioFilePath}`, () => {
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
 * @param {string} scenarioFilePath - Path to .autotest.json
 * @param {object} scenarioSpec - The scenario definition object (name, inputs, expected, etc.)
 * @param {object} [options] - Optional settings: { expect, classRegistry, record, loadModule, targetId }
 */
async function executeAutotestScenario(scenarioFilePath, scenarioSpec, options = {}) {
  const hydrator = new AutotestHydrator();
  const resolvedPath = path.resolve(scenarioFilePath);
  let doc = docCache.get(resolvedPath);
  if (!doc) {
    doc = hydrator.loader.loadScenarioFile(resolvedPath);
    docCache.set(resolvedPath, doc);
  }

  // Find matching target definition for this scenario
  const requestedTargetId = options.targetId || scenarioSpec.$target_id || null;
  let matchedTarget = null;
  for (const target of doc.targets || []) {
    if (requestedTargetId && target.id !== requestedTargetId) {
      continue;
    }
    for (const sc of target.scenarios || []) {
      if (sc.name === scenarioSpec.name) {
        matchedTarget = target;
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
  if (envKey !== (executeAutotestScenario._lastEnvKey || '')) {
    if (envKey !== '' || executeAutotestScenario._lastEnvKey) {
      moduleCache.clear();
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
    executeAutotestScenario._lastEnvKey = envKey;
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
              const bust = preEnv ? `?autotest_env=${encodeURIComponent(envKey)}` : '';
              mod = await import(pathToFileURL(candidate).href + bust);
            }
          }
          if (mod) {
            moduleCache.set(candidate, mod);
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
      throw new Error(
        `Failed to load target "${className}" from ${doc.source.file}: ${lastLoadError.message}`
      );
    }
  }

  const expectFn = options.expect || (typeof expect === 'function' ? expect : null);
  const record = options.record !== undefined ? options.record : Boolean(process.env.AUTOTEST_RECORD);

  await hydrator.executeScenario(
    resolvedPath,
    matchedTarget,
    scenarioSpec,
    classRegistry,
    expectFn,
    { record }
  );

  if (record) {
    hydrator.flushRecordings();
  }
  } finally {
    restorePreLoadSeams();
  }
}

module.exports = {
  AutotestHydrator,
  createAutotestSuite,
  executeAutotestScenario,
  Loader,
  DtoHydrator,
  MockBinder,
  TargetInvoker,
  OutcomeAsserter,
  RecorderHook,
  SeamController,
  ModuleStubber,
};
