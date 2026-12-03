const fs = require('fs');
const path = require('path');
const { types: utilTypes } = require('util');

/**
 * RecorderHook: stages recorded outcomes to .clinch.staging.json
 * and merges them back after verification.
 */
class RecorderHook {
  constructor() {
    this.stagingEntries = new Map();
  }

  /**
   * Record an actual outcome for a scenario.
   * @param {string} scenarioFile - Path to the .clinch.json file
   * @param {string} targetId - Target identifier (e.g. "OrderService.charge")
   * @param {string} scenarioName - Scenario name
   * @param {{ result: any, error: any }} outcome
   */
  recordOutcome(scenarioFile, targetId, scenarioName, outcome, options = {}) {
    const key = scenarioFile;
    if (!this.stagingEntries.has(key)) {
      this.stagingEntries.set(key, []);
    }

    const entry = {
      target: targetId,
      scenario: scenarioName,
      recorded_at: new Date().toISOString(),
      mode: 'recorded',
    };

    if (outcome.error) {
      const rawMsg = outcome.error.message || '';
      // Coverage instrumentation (istanbul `cov_xxx()`) leaks into error messages: don't assert on those
      const safeMsg = /cov_[0-9a-z]+\(/i.test(rawMsg) ? '' : rawMsg;
      entry.expected = {
        outcome: 'exception',
        exception_type: outcome.error.constructor ? outcome.error.constructor.name : 'Error',
        message_contains: safeMsg,
      };
    } else if (typeof outcome.result === 'function') {
      entry.expected = {
        outcome: 'return',
        type: 'function',
      };
    } else if (options.nonDeterministic || this._hasRecentTimestamp(outcome.result)) {
      const res = outcome.result;
      const resType = (res !== null && res !== undefined && typeof res === 'object' && res.constructor)
        ? res.constructor.name
        : (res === null ? 'null' : typeof res);
      entry.expected = {
        outcome: 'return',
        type: resType,
      };
    } else if (this._isOpaqueRuntimeObject(outcome.result)) {
      const ctorName = outcome.result.constructor && outcome.result.constructor.name;
      const safeType = Array.isArray(outcome.result)
        ? 'Array'
        : ((!ctorName || ctorName === 'Object' || /^[0-9a-f]{12,}$/i.test(ctorName)) ? 'object' : ctorName);
      entry.expected = {
        outcome: 'return',
        type: safeType,
      };
    } else {
      entry.expected = {
        outcome: 'return',
        value: this._serializeValue(outcome.result),
      };
    }

    if (Array.isArray(outcome.events) && outcome.events.length > 0 && entry.expected.outcome === 'return') {
      entry.expected.expected_events = outcome.events.map(ev => {
        const outEv = { name: ev.name || String(ev) };
        if (
          Array.isArray(ev.payload)
          && ev.payload.length > 0
          && !this._hasRecentTimestamp(ev.payload)
          && !this._isOpaqueRuntimeObject(ev.payload)
        ) {
          outEv.payload = this._serializeValue(ev.payload);
        }
        return outEv;
      });
    }

    if (options.coverage && typeof options.coverage === 'object') {
      entry.coverage = options.coverage;
    }
    if (options.throwSite) {
      entry.throw_site = String(options.throwSite);
    }
    if (options.mockTrace && typeof options.mockTrace === 'object' && Object.keys(options.mockTrace).length > 0) {
      const sortedTrace = {};
      for (const tk of Object.keys(options.mockTrace).sort()) {
        sortedTrace[tk] = options.mockTrace[tk];
      }
      entry.mock_trace = sortedTrace;
    }

    this.stagingEntries.get(key).push(entry);
  }

  /**
   * Stage an unrecordable scenario entry when loading or constructing the target fails before invocation.
   * @param {string} scenarioFile
   * @param {string} targetId
   * @param {string} scenarioName
   * @param {string} skipReason
   */
  recordUnrecordable(scenarioFile, targetId, scenarioName, skipReason) {
    const key = scenarioFile;
    if (!this.stagingEntries.has(key)) {
      this.stagingEntries.set(key, []);
    }
    const reason = String(skipReason || 'unrecordable').slice(0, 240);
    this.stagingEntries.get(key).push({
      target: targetId,
      scenario: scenarioName,
      recorded_at: new Date().toISOString(),
      mode: 'unrecordable',
      status: 'unrecordable',
      skip_reason: reason,
      expected: { outcome: 'no_crash' },
    });
  }

  extractThrowSite(err, sourceFile) {
    if (!err || typeof err.stack !== 'string') return null;
    const normSource = sourceFile ? String(sourceFile).replace(/\\/g, '/').replace(/^\.\//, '') : '';
    const sourceBase = normSource ? path.basename(normSource) : '';
    const frames = [];
    for (const rawLine of err.stack.split('\n')) {
      const m = rawLine.match(/\(?((?:file:\/\/\/?)?[^():\n]+):(\d+):(\d+)\)?\s*$/);
      if (!m) continue;
      let file = m[1];
      if (file.startsWith('file://')) {
        try {
          const { fileURLToPath } = require('url');
          file = fileURLToPath(file);
        } catch (_) {
          file = file.replace(/^file:\/\//, '');
        }
      }
      file = file.replace(/\\/g, '/');
      if (file.includes('/adapters/hydrators/jest-clinch/') || file.startsWith('node:')) {
        continue;
      }
      frames.push({ file, line: Number.parseInt(m[2], 10) });
    }
    if (normSource) {
      for (const f of frames) {
        if (f.file.endsWith('/' + normSource) || f.file === normSource) {
          return `${normSource}:${f.line}`;
        }
      }
      if (sourceBase) {
        for (const f of frames) {
          if (path.basename(f.file) === sourceBase) {
            return `${sourceBase}:${f.line}`;
          }
        }
      }
    }
    if (frames.length > 0) {
      return `${path.basename(frames[0].file)}:${frames[0].line}`;
    }
    return null;
  }

  /**
   * Flush all staged entries to .clinch.staging.json files.
   * @returns {string[]} List of staging file paths written
   */
  flush() {
    const written = [];
    for (const [scenarioFile, entries] of this.stagingEntries) {
      const dir = path.dirname(scenarioFile);
      const base = path.basename(scenarioFile, '.clinch.json');
      const stagingPath = path.join(dir, `${base}.clinch.staging.json`);

      let existing = [];
      if (fs.existsSync(stagingPath)) {
        try {
          const parsed = JSON.parse(fs.readFileSync(stagingPath, 'utf8'));
          if (Array.isArray(parsed)) {
            existing = parsed;
          }
        } catch (_) {
          existing = [];
        }
      }

      const merged = [...existing];
      for (const entry of entries) {
        const idx = merged.findIndex(e => e.target === entry.target && e.scenario === entry.scenario);
        if (idx >= 0) {
          merged[idx] = entry;
        } else {
          merged.push(entry);
        }
      }
      fs.writeFileSync(stagingPath, JSON.stringify(merged, null, 2), 'utf8');
      written.push(stagingPath);
    }
    this.stagingEntries.clear();
    return written;
  }

  /**
   * Merge verified staging entries back into the main .clinch.json.
   * @param {string} stagingPath - Path to .clinch.staging.json
   * @returns {boolean} Whether merge succeeded
   */
  mergeVerifiedStaging(stagingPath) {
    if (!fs.existsSync(stagingPath)) {
      return false;
    }

    const entries = JSON.parse(fs.readFileSync(stagingPath, 'utf8'));
    const mainPath = stagingPath.replace('.staging.json', '.json');

    if (!fs.existsSync(mainPath)) {
      return false;
    }

    const doc = JSON.parse(fs.readFileSync(mainPath, 'utf8'));

    for (const entry of entries) {
      const target = (doc.targets || []).find(t => t.id === entry.target);
      if (!target) continue;

      if (entry.status === 'pruned') {
        if (Array.isArray(target.scenarios)) {
          target.scenarios = target.scenarios.filter(s => {
            if (s.name !== entry.scenario) return true;
            return Boolean(s.locked) || s.mode === 'manual';
          });
        }
        continue;
      }

      const existing = (target.scenarios || []).find(s => s.name === entry.scenario);
      if (existing) {
        existing.expected = entry.expected;
        existing.mode = 'recorded';
        delete existing.stale;
        if (entry.lock_on_approve === true) {
          existing.locked = true;
        }
      } else {
        if (!target.scenarios) target.scenarios = [];
        const created = {
          name: entry.scenario,
          mode: 'recorded',
          inputs: [],
          expected: entry.expected,
        };
        if (entry.lock_on_approve === true) {
          created.locked = true;
        }
        target.scenarios.push(created);
      }
    }

    if (doc.fixtures && typeof doc.fixtures === 'object') {
      const usedKeys = new Set();
      for (const target of doc.targets || []) {
        for (const sc of target.scenarios || []) {
          for (const m of sc.mocks || []) {
            if (m && typeof m.$ref === 'string' && m.$ref.startsWith('#/fixtures/')) {
              usedKeys.add(m.$ref.slice('#/fixtures/'.length));
            }
          }
        }
      }
      for (const key of Object.keys(doc.fixtures)) {
        if (!usedKeys.has(key)) {
          delete doc.fixtures[key];
        }
      }
    }

    fs.writeFileSync(mainPath, JSON.stringify(doc, null, 2), 'utf8');
    fs.unlinkSync(stagingPath);
    return true;
  }

  _hasRecentTimestamp(result) {
    if (result === null || result === undefined) {
      return false;
    }
    const now = Date.now();
    if (typeof result === 'number') {
      return Math.abs(now - result) < 2 * 60 * 60 * 1000;
    }
    let json;
    if (typeof result === 'string') {
      json = result;
    } else if (typeof result === 'object') {
      try {
        json = JSON.stringify(this._serializeValue(result));
      } catch (_) {
        return false;
      }
    } else {
      return false;
    }
    if (!json) return false;
    // 1. ISO-8601 timestamps within +-24h of Date.now()
    const reIso = /\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?/g;
    let m;
    while ((m = reIso.exec(json)) !== null) {
      const t = Date.parse(m[0]);
      if (!Number.isNaN(t) && Math.abs(now - t) < 24 * 60 * 60 * 1000) {
        return true;
      }
    }
    // 2. Epoch millisecond numbers inside serialized values within +-2h of Date.now() (e.g. Luxon DateTime.ts)
    const reEpoch = /\b(1[7-9]\d{11})\b/g;
    while ((m = reEpoch.exec(json)) !== null) {
      const ts = Number(m[1]);
      if (Math.abs(now - ts) < 2 * 60 * 60 * 1000) {
        return true;
      }
    }
    // 3. Formatted current date/time strings (e.g. date-fns formatISO, intlFormat, formatRFC7231, toLocaleString, toLocaleTimeString)
    const nowDate = new Date(now);
    const isoDay = nowDate.toISOString().slice(0, 10);
    const localTime = nowDate.toTimeString().slice(0, 8);
    const utcTime = nowDate.toISOString().slice(11, 19);
    const localeDate = nowDate.toLocaleDateString('en-US');
    if (
      json.includes(isoDay)
      || json.includes(localTime)
      || json.includes(utcTime)
      || json.includes(localeDate)
      || /\b\d{1,2}:\d{2}:\d{2}\s*(?:AM|PM)\b/i.test(json)
    ) {
      return true;
    }
    // 4. Random hex / compound hash tokens (e.g. NestJS dynamic module tokens "<21-hex>:<64-sha256>")
    if (/\b[0-9a-f]{16,}:[0-9a-f]{32,}\b/i.test(json)) {
      return true;
    }
    return false;
  }

  _isOpaqueRuntimeObject(value, depth = 0, seen = new WeakSet()) {
    if (
      !value
      || typeof value !== 'object'
      || value instanceof Date
      || value instanceof RegExp
      || Buffer.isBuffer(value)
      || ArrayBuffer.isView(value)
      || value instanceof Error
    ) {
      return false;
    }
    if (depth > 4 || seen.has(value)) {
      return true;
    }
    if (value === globalThis) {
      return true;
    }
    if (utilTypes.isProxy(value)
      || utilTypes.isGeneratorObject(value)
      || (typeof value.next === 'function' && typeof value[Symbol.iterator] === 'function')) {
      return true;
    }
    seen.add(value);
    try {
      if (Array.isArray(value)) {
        const limit = Math.min(value.length, 16);
        for (let i = 0; i < limit; i++) {
          const el = value[i];
          if (el && typeof el === 'object' && this._isOpaqueRuntimeObject(el, depth + 1, seen)) {
            return true;
          }
        }
        return false;
      }

      const HOST_CLASSES = new Set([
        'URLSearchParams', 'URL', 'Request', 'Response', 'Headers', 'FormData', 'Blob', 'File',
        'ReadableStream', 'WritableStream', 'TransformStream', 'ReadableStreamDefaultReader',
        'WritableStreamDefaultWriter', 'AbortController', 'AbortSignal', 'EventTarget',
      ]);
      const ctorName = value.constructor && value.constructor.name;
      if (ctorName && (HOST_CLASSES.has(ctorName) || /^[0-9a-f]{12,}$/i.test(ctorName))) {
        return true;
      }
      if (Object.getOwnPropertySymbols(value).length > 0) {
        return true;
      }
      if (value.constructor === Map) {
        if (value.size > 16) {
          return true;
        }
        let count = 0;
        for (const [k, v] of value.entries()) {
          if (count++ >= 16) break;
          if ((k && typeof k === 'object' && this._isOpaqueRuntimeObject(k, depth + 1, seen))
            || (v && typeof v === 'object' && this._isOpaqueRuntimeObject(v, depth + 1, seen))) {
            return true;
          }
        }
        return false;
      }
      if (value.constructor === Set) {
        if (value.size > 16) {
          return true;
        }
        let count = 0;
        for (const v of value.values()) {
          if (count++ >= 16) break;
          if (v && typeof v === 'object' && this._isOpaqueRuntimeObject(v, depth + 1, seen)) {
            return true;
          }
        }
        return false;
      }
      // Subclasses of Map/Set (e.g. NestJS ModulesContainer extends Map) are opaque runtime containers
      if (value instanceof Map || value instanceof Set) {
        return true;
      }

      const keys = Object.keys(value);
      if (ctorName === 'Object') {
        const limit = Math.min(keys.length, 32);
        for (let i = 0; i < limit; i++) {
          const key = keys[i];
          let prop;
          try {
            prop = value[key];
          } catch (_) {
            return true;
          }
          if ((key === 'name' || key === 'id' || key === '_id') && typeof prop === 'string' && /^[0-9a-f]{20,}$/i.test(prop)) {
            return true;
          }
          if (prop && typeof prop === 'object' && this._isOpaqueRuntimeObject(prop, depth + 1, seen)) {
            return true;
          }
        }
        return false;
      }

      if (keys.length > 12) {
        return true;
      }
      for (const key of keys) {
        let prop;
        try {
          prop = value[key];
        } catch (_) {
          return true;
        }
        if (
          typeof prop === 'function'
          || prop === value
          || (prop instanceof Map && (prop.constructor !== Map || prop.size > 16))
          || (prop instanceof Set && (prop.constructor !== Set || prop.size > 16))
        ) {
          return true;
        }
        if (prop && typeof prop === 'object') {
          if (!Array.isArray(prop)) {
            const pName = prop.constructor && prop.constructor.name;
            if (pName && HOST_CLASSES.has(pName)) {
              return true;
            }
            for (const subKey of Object.keys(prop)) {
              try {
                if (typeof prop[subKey] === 'function') {
                  return true;
                }
              } catch (_) {
                return true;
              }
            }
          }
          if (this._isOpaqueRuntimeObject(prop, depth + 1, seen)) {
            return true;
          }
        }
      }
      return false;
    } finally {
      seen.delete(value);
    }
  }

  _serializeValue(value, depth = 0, seen = new WeakSet()) {
    if (value === undefined) return { $type: 'Undefined' };
    if (value === null) return null;
    if (typeof value === 'function') return { $type: 'Function' };
    if (typeof value === 'symbol') return { $type: 'Symbol', description: value.description || '' };
    if (typeof value === 'bigint') return value.toString();
    if (typeof value === 'number') {
      if (!Number.isFinite(value)) {
        return { $type: 'Number', value: String(value) };
      }
      if (Object.is(value, -0)) {
        return 0;
      }
    }
    if (typeof value !== 'object') return value;
    if (depth > 8 || seen.has(value)) return null;

    if (value instanceof Date) {
      return { $type: 'Date', value: Number.isNaN(value.getTime()) ? 'NaN' : value.toISOString() };
    }
    if (value instanceof RegExp) {
      return { $type: 'RegExp', source: value.source, flags: value.flags };
    }
    if (Buffer.isBuffer(value)) {
      return { $type: 'Buffer', data: Array.from(value) };
    }
    if (ArrayBuffer.isView(value)) {
      return { $type: value.constructor.name, data: Array.from(value) };
    }

    seen.add(value);
    try {
      if (value.constructor === Map) {
        return {
          $type: 'Map',
          entries: Array.from(value.entries()).map(([k, v]) => [
            this._serializeValue(k, depth + 1, seen),
            this._serializeValue(v, depth + 1, seen),
          ]),
        };
      }

      if (value.constructor === Set) {
        return {
          $type: 'Set',
          values: Array.from(value.values()).map(v => this._serializeValue(v, depth + 1, seen)),
        };
      }

      if (Array.isArray(value)) {
        return value.map(item => this._serializeValue(item, depth + 1, seen));
      }

      if (value instanceof Error) {
        const props = { message: value.message, name: value.name };
        for (const key of Object.keys(value)) {
          props[key] = this._serializeValue(value[key], depth + 1, seen);
        }
        return { $type: value.constructor ? value.constructor.name : 'Error', $error: true, $props: props };
      }

      if (value instanceof String) {
        const extraProps = {};
        let hasExtra = false;
        const len = value.length;
        for (const k of Object.keys(value)) {
          const n = Number(k);
          if (Number.isInteger(n) && n >= 0 && n < len && String(n) === k) continue;
          try {
            extraProps[k] = this._serializeValue(value[k], depth + 1, seen);
          } catch (_) {
            extraProps[k] = null;
          }
          hasExtra = true;
        }
        return hasExtra
          ? { $type: 'String', value: value.valueOf(), $props: extraProps }
          : { $type: 'String', value: value.valueOf() };
      }

      if (value instanceof Boolean) {
        return { $type: 'Boolean', value: value.valueOf() };
      }

      if (value.constructor && value.constructor.name !== 'Object') {
        const obj = { $type: value.constructor.name, $props: {} };
        for (const key of Object.keys(value)) {
          try {
            obj.$props[key] = this._serializeValue(value[key], depth + 1, seen);
          } catch (_) {
            obj.$props[key] = null;
          }
        }
        return obj;
      }

      const plain = {};
      for (const key of Object.keys(value)) {
        try {
          plain[key] = this._serializeValue(value[key], depth + 1, seen);
        } catch (_) {
          plain[key] = null;
        }
      }
      return plain;
    } finally {
      seen.delete(value);
    }
  }
}

module.exports = { RecorderHook };
