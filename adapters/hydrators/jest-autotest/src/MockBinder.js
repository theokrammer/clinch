/**
 * MockBinder: creates mocks for vi.fn() (Vitest) or jest.fn() (Jest),
 * wiring argument matchers, sequential returns, and call count expectations.
 */
class MockBinder {
  constructor(dtoHydrator) {
    this.dtoHydrator = dtoHydrator;
  }

  /**
   * Build a mock object for a dependency interface/class.
   * @param {object[]} mockSpecs - Array of { target, when_args, returns, expect_calls }
   * @param {object} classRegistry - Map of type names to constructors for hydration
   * @returns {{ mock: object, verify: () => void }}
   */
  createMock(mockSpecs, classRegistry = {}, options = {}) {
    const traceSink = options.traceSink && typeof options.traceSink === 'object' ? options.traceSink : null;
    const mock = (options.baseProps && typeof options.baseProps === 'object')
      ? { ...options.baseProps }
      : {};
    const verifiers = [];

    // Group specs by methodName so multiple `when_args` fixtures on the same method dispatch cleanly
    const byMethod = new Map();
    for (const spec of mockSpecs) {
      const target = spec.target || '';
      const parts = target.includes('::') ? target.split('::') : target.split('.');
      const methodName = parts[parts.length - 1];
      if (!byMethod.has(methodName)) {
        byMethod.set(methodName, []);
      }
      byMethod.get(methodName).push(spec);
    }

    for (const [methodName, specsForMethod] of byMethod.entries()) {
      const perSpecState = specsForMethod.map(() => ({ callIndex: 0, calls: 0 }));
      const allCallLog = [];

      const invokeSpec = (spec, state, actualArgs) => {
        state.calls += 1;
        if (spec.mutate_args) {
          for (const [idxStr, mutation] of Object.entries(spec.mutate_args)) {
            const idx = parseInt(idxStr, 10);
            if (actualArgs[idx] && typeof actualArgs[idx] === 'object' && typeof mutation === 'object') {
              Object.assign(actualArgs[idx], this.dtoHydrator.hydrate(mutation, classRegistry));
            }
          }
        }

        const returns = spec.returns || [];
        if (returns.length === 0) {
          return undefined;
        }
        const retSpec = state.callIndex < returns.length ? returns[state.callIndex] : returns[returns.length - 1];
        state.callIndex++;

        if (retSpec && retSpec.exception) {
          const ErrorClass = classRegistry[retSpec.exception.type] || Error;
          throw new ErrorClass(retSpec.exception.message || '');
        }
        if (retSpec && retSpec.reject) {
          const ErrorClass = classRegistry[retSpec.reject.type] || Error;
          return Promise.reject(new ErrorClass(retSpec.reject.message || ''));
        }

        let value;
        if (retSpec && retSpec.return !== undefined) {
          value = retSpec.return;
        } else if (retSpec && retSpec.value !== undefined) {
          value = retSpec.value;
        } else {
          value = retSpec;
        }
        return this.dtoHydrator.hydrate(value, classRegistry);
      };

      const mockFn = (...actualArgs) => {
        allCallLog.push(actualArgs);
        if (traceSink) {
          const traceKey = (specsForMethod[0] && specsForMethod[0].target) || methodName;
          traceSink[traceKey] = (traceSink[traceKey] || 0) + 1;
        }

        if (specsForMethod.length === 1) {
          const spec = specsForMethod[0];
          const whenArgs = spec.when_args || [];
          for (let i = 0; i < whenArgs.length; i++) {
            if (actualArgs[i] !== undefined) {
              this._assertArgMatch(whenArgs[i], actualArgs[i]);
            }
          }
          return invokeSpec(spec, perSpecState[0], actualArgs);
        }

        // Multiple specs on same method: try `when_args` specs first without throwing, then catch-all
        for (let sIdx = 0; sIdx < specsForMethod.length; sIdx++) {
          const spec = specsForMethod[sIdx];
          const whenArgs = spec.when_args || [];
          if (whenArgs.length > 0 && this._matchesAllArgs(whenArgs, actualArgs)) {
            return invokeSpec(spec, perSpecState[sIdx], actualArgs);
          }
        }
        for (let sIdx = 0; sIdx < specsForMethod.length; sIdx++) {
          const spec = specsForMethod[sIdx];
          if (!spec.when_args || spec.when_args.length === 0) {
            return invokeSpec(spec, perSpecState[sIdx], actualArgs);
          }
        }
        return undefined;
      };

      mockFn._autotestCallLog = allCallLog;
      mockFn._autotestSpec = specsForMethod[0];
      mock[methodName] = mockFn;

      specsForMethod.forEach((spec, sIdx) => {
        const expectCalls = spec.expect_calls !== undefined ? spec.expect_calls : null;
        if (expectCalls !== null) {
          verifiers.push(() => {
            const actual = specsForMethod.length === 1 ? allCallLog.length : perSpecState[sIdx].calls;
            if (actual !== expectCalls) {
              throw new Error(
                `Mock ${spec.target || methodName}: expected ${expectCalls} call(s) but got ${actual}`
              );
            }
          });
        }
      });
    }

    const finalMock = options.recursive
      ? this._createRecursiveProxy(mock, 0, 4, options.eventSink || null, traceSink)
      : mock;

    if (Array.isArray(options.eventSink)) {
      for (const evMethod of ['emit', 'dispatch', 'trigger']) {
        if (typeof mock[evMethod] === 'function') {
          const origFn = mock[evMethod];
          mock[evMethod] = (...args) => {
            if (args.length > 0 && args[0] !== undefined && args[0] !== null) {
              const evName = typeof args[0] === 'string'
                ? args[0]
                : (args[0] && args[0].constructor ? args[0].constructor.name : String(args[0]));
              options.eventSink.push({ name: evName, payload: args.slice(1) });
            }
            return origFn(...args);
          };
        }
      }
    }

    return {
      mock: finalMock,
      verify: () => {
        for (const v of verifiers) {
          v();
        }
      }
    };
  }

  _createRecursiveProxy(baseTarget = {}, depth = 0, maxDepth = 4, eventSink = null, traceSink = null) {
    const stubCache = new Map();
    const ignoredKeys = new Set([
      'then', 'catch', 'finally', '$$typeof', 'asymmetricMatch', 'nodeType',
      'toJSON', '@@__IMMUTABLE_ITERABLE__@@', '@@__IMMUTABLE_RECORD__@@',
      'constructor', 'prototype', '__esModule', 'default', 'inspect', 'valueOf',
      'length', 'size', 'toString', 'Symbol(nodejs.util.inspect.custom)'
    ]);

    const proxy = new Proxy(baseTarget, {
      get: (target, prop, receiver) => {
        if (Reflect.has(target, prop)) {
          return Reflect.get(target, prop, receiver);
        }
        if (prop === Symbol.iterator) {
          return function* () {};
        }
        if (typeof prop === 'symbol' || ignoredKeys.has(String(prop))) {
          return undefined;
        }
        const key = String(prop);
        if (stubCache.has(key)) {
          return stubCache.get(key);
        }

        const fn = (..._args) => {
          if (traceSink) {
            const tk = 'proxy.' + key;
            traceSink[tk] = (traceSink[tk] || 0) + 1;
          }
          const kl = key.toLowerCase();
          if (key === 'get' && typeof _args[0] === 'function') {
            try {
              return new _args[0]();
            } catch (_) {}
          }
          if (key === 'values' || key === 'keys' || key === 'entries') {
            return [][Symbol.iterator]();
          }
          if (key === 'forEach') {
            return undefined;
          }
          if (key === 'has') {
            return false;
          }
          if (key === 'set' || key === 'add') {
            return proxy;
          }
          if (/^(set|add|with|use|register|pipe|on|once|off|emit|dispatch|trigger|subscribe|unsubscribe|append|prepend|push|configure|enable|disable)[A-Z_]?/.test(key)) {
            if ((key === 'emit' || key === 'dispatch' || key === 'trigger') && Array.isArray(eventSink) && _args.length > 0) {
              const evName = typeof _args[0] === 'string'
                ? _args[0]
                : (_args[0] && _args[0].constructor ? _args[0].constructor.name : String(_args[0]));
              const evEntry = { name: evName };
              if (_args.length > 1) {
                evEntry.payload = _args.slice(1);
              }
              eventSink.push(evEntry);
            }
            return proxy;
          }
          if (/^(is|has|can|should|supports|contains|includes|exists)[A-Z]/.test(key)) {
            return false;
          }
          if (/^(getModules|getProviders|getControllers|getExports|getImports|getMiddlewares|getRoutes|getNonAliasProviders|getInjectables)$/.test(key)) {
            return new Map();
          }
          if (/^(getAll|getGlobal|getMetadata|scan|list|find|extract)/.test(key)
            || (kl.endsWith('s') && !['options', 'status', 'address', 'class', 'prefix', 'alias'].some(s => kl.endsWith(s)))) {
            return [];
          }
          if (/^(count|getCount|getLength|getStatus|getPort)$/.test(key)) {
            return 0;
          }
          if (/^(getPrefix|getGlobalPrefix|getName|getPath|getMethod|getType|getKey|getId|getToken|getVersion|getHost)$/.test(key)) {
            return '';
          }
          if (depth < maxDepth) {
            return this._createRecursiveProxy({}, depth + 1, maxDepth, eventSink, traceSink);
          }
          return {};
        };
        stubCache.set(key, fn);
        return fn;
      },
    });
    return proxy;
  }

  _assertArgMatch(matcher, actual) {
    if (matcher === null || matcher === undefined) return;

    if (typeof matcher === 'object' && matcher['$matcher']) {
      const type = matcher['$matcher'];
      switch (type) {
        case 'any':
          return;
        case 'type':
          if (typeof actual !== matcher.expected) {
            throw new Error(
              `Argument type mismatch: expected ${matcher.expected}, got ${typeof actual}`
            );
          }
          return;
        case 'gt':
          if (!(actual > matcher.value)) {
            throw new Error(`Expected > ${matcher.value}, got ${actual}`);
          }
          return;
        case 'gte':
          if (!(actual >= matcher.value)) {
            throw new Error(`Expected >= ${matcher.value}, got ${actual}`);
          }
          return;
        case 'lt':
          if (!(actual < matcher.value)) {
            throw new Error(`Expected < ${matcher.value}, got ${actual}`);
          }
          return;
        case 'regex':
          if (!new RegExp(matcher.pattern).test(actual)) {
            throw new Error(`Expected to match /${matcher.pattern}/, got ${actual}`);
          }
          return;
        case 'exact':
          if (actual !== matcher.value) {
            throw new Error(`Exact match failed: expected ${JSON.stringify(matcher.value)}, got ${JSON.stringify(actual)}`);
          }
          return;
        case 'range':
          const min = matcher.min !== undefined ? matcher.min : -Infinity;
          const max = matcher.max !== undefined ? matcher.max : Infinity;
          if (actual < min || actual > max) {
            throw new Error(`Range mismatch: ${actual} not in [${min}, ${max}]`);
          }
          return;
        case 'subset':
          if (!actual || typeof actual !== 'object') {
            throw new Error(`Subset mismatch: actual is not an object`);
          }
          for (const [k, v] of Object.entries(matcher.subset || {})) {
            if (!(k in actual) || actual[k] !== v) {
              throw new Error(`Subset mismatch on key "${k}": expected ${JSON.stringify(v)}, got ${JSON.stringify(actual[k])}`);
            }
          }
          return;
        default:
          throw new Error(`Unknown matcher type: ${type}`);
      }
    }

    // Exact match
    if (actual !== matcher) {
      throw new Error(`Argument mismatch: expected ${JSON.stringify(matcher)}, got ${JSON.stringify(actual)}`);
    }
  }

  _matchesAllArgs(whenArgs, actualArgs) {
    for (let i = 0; i < whenArgs.length; i++) {
      if (actualArgs[i] === undefined && whenArgs[i] !== undefined) {
        return false;
      }
      try {
        this._assertArgMatch(whenArgs[i], actualArgs[i]);
      } catch (_) {
        return false;
      }
    }
    return true;
  }
}

module.exports = { MockBinder };
