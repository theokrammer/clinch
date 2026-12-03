/**
 * SeamController: installs deterministic runtime test seams (Clock, PRNG/Crypto, HTTP fetch, FS map)
 * from scenario.seams and restores globals/modules unconditionally via the returned cleanup callback.
 */
class SeamController {
  /**
   * @param {object} seams - { clock_iso?, rng_seed?, http_responses?, fs_files? }
   * @returns {() => void} restore callback
   */
  static apply(seams = {}) {
    if (!seams || typeof seams !== 'object') {
      return () => {};
    }

    const fs = require('fs');
    const path = require('path');
    const nodeCrypto = require('crypto');

    const OriginalDate = globalThis.Date;
    const origRandom = Math.random;
    const hadFetch = Object.prototype.hasOwnProperty.call(globalThis, 'fetch');
    const origFetch = globalThis.fetch;
    const origGetRandomValues = globalThis.crypto && typeof globalThis.crypto.getRandomValues === 'function'
      ? globalThis.crypto.getRandomValues
      : null;
    const origRandomBytes = typeof nodeCrypto.randomBytes === 'function' ? nodeCrypto.randomBytes : null;
    const origRandomUUID = typeof nodeCrypto.randomUUID === 'function' ? nodeCrypto.randomUUID : null;
    const origReadFileSync = fs.readFileSync;
    const origExistsSync = fs.existsSync;
    const origPromisesReadFile = fs.promises && typeof fs.promises.readFile === 'function' ? fs.promises.readFile : null;
    const hadClinchFs = Object.prototype.hasOwnProperty.call(globalThis, '__CLINCH_FS__');
    const origClinchFs = globalThis.__CLINCH_FS__;

    let datePatched = false;
    let randomPatched = false;
    let cryptoPatched = false;
    let nodeRandomBytesPatched = false;
    let nodeRandomUuidPatched = false;
    let fetchPatched = false;
    let fsPatched = false;
    let nodeFsPatched = false;
    const savedEnv = [];

    if (seams.env_vars && typeof seams.env_vars === 'object') {
      for (const [k, v] of Object.entries(seams.env_vars)) {
        if (!k) continue;
        savedEnv.push([k, Object.prototype.hasOwnProperty.call(process.env, k), process.env[k]]);
        process.env[k] = v === undefined || v === null ? '' : String(v);
      }
    }

    if (typeof seams.clock_iso === 'string' && seams.clock_iso.length > 0) {
      const fixedMs = OriginalDate.parse(seams.clock_iso);
      if (!Number.isNaN(fixedMs)) {
        class ClinchFrozenDate extends OriginalDate {
          constructor(...args) {
            if (args.length === 0) {
              super(fixedMs);
            } else {
              super(...args);
            }
          }
          static now() {
            return fixedMs;
          }
        }
        ClinchFrozenDate.UTC = OriginalDate.UTC;
        ClinchFrozenDate.parse = OriginalDate.parse;
        const DateProxy = new Proxy(ClinchFrozenDate, {
          apply(_target, _thisArg, args) {
            if (args.length === 0) {
              return new OriginalDate(fixedMs).toString();
            }
            return OriginalDate(...args);
          },
        });
        globalThis.Date = DateProxy;
        datePatched = true;
      }
    }

    if (typeof seams.rng_seed === 'number' && Number.isFinite(seams.rng_seed)) {
      let state = (seams.rng_seed >>> 0) || 1;
      const nextFloat = () => {
        state = (state + 0x6D2B79F5) >>> 0;
        let t = Math.imul(state ^ (state >>> 15), 1 | state);
        t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
        return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
      };
      Math.random = nextFloat;
      randomPatched = true;
      if (globalThis.crypto && origGetRandomValues) {
        try {
          globalThis.crypto.getRandomValues = (typedArray) => {
            const bytes = new Uint8Array(typedArray.buffer, typedArray.byteOffset, typedArray.byteLength);
            for (let i = 0; i < bytes.length; i++) {
              bytes[i] = Math.floor(nextFloat() * 256);
            }
            return typedArray;
          };
          cryptoPatched = true;
        } catch (_) {
          // Some Node runtimes define crypto.getRandomValues as read-only
        }
      }
      if (origRandomBytes) {
        try {
          nodeCrypto.randomBytes = (size, cb) => {
            const buf = Buffer.alloc(size);
            for (let i = 0; i < size; i++) {
              buf[i] = Math.floor(nextFloat() * 256);
            }
            if (typeof cb === 'function') {
              cb(null, buf);
              return undefined;
            }
            return buf;
          };
          nodeRandomBytesPatched = true;
        } catch (_) {}
      }
      if (origRandomUUID) {
        try {
          nodeCrypto.randomUUID = () => {
            const bytes = Buffer.alloc(16);
            for (let i = 0; i < 16; i++) {
              bytes[i] = Math.floor(nextFloat() * 256);
            }
            bytes[6] = (bytes[6] & 0x0f) | 0x40;
            bytes[8] = (bytes[8] & 0x3f) | 0x80;
            const hex = bytes.toString('hex');
            return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
          };
          nodeRandomUuidPatched = true;
        } catch (_) {}
      }
    }

    if (seams.http_responses && typeof seams.http_responses === 'object' && Object.keys(seams.http_responses).length > 0) {
      const responses = seams.http_responses;
      globalThis.fetch = async (url, _init) => {
        const urlStr = typeof url === 'string' ? url : (url && url.url ? url.url : String(url));
        let spec = responses[urlStr];
        if (spec === undefined) {
          for (const [k, v] of Object.entries(responses)) {
            if (k !== 'default' && urlStr.includes(k)) {
              spec = v;
              break;
            }
          }
        }
        if (spec === undefined) {
          spec = responses.default || { status: 200, body: {} };
        }
        const status = typeof spec.status === 'number' ? spec.status : 200;
        const body = spec.body !== undefined ? spec.body : spec;
        const textBody = typeof body === 'string' ? body : JSON.stringify(body);
        return {
          ok: status >= 200 && status < 300,
          status,
          statusText: status >= 200 && status < 300 ? 'OK' : 'Error',
          headers: new Map(Object.entries(spec.headers || {})),
          json: async () => (typeof body === 'string' ? JSON.parse(body) : body),
          text: async () => textBody,
        };
      };
      fetchPatched = true;
    }

    if (seams.fs_files && typeof seams.fs_files === 'object' && Object.keys(seams.fs_files).length > 0) {
      const fsMap = Object.assign({}, seams.fs_files);
      globalThis.__CLINCH_FS__ = fsMap;
      fsPatched = true;

      const lookupFs = (filePath) => {
        const pStr = typeof filePath === 'string' ? filePath : (filePath && filePath.pathname ? filePath.pathname : String(filePath));
        if (Object.prototype.hasOwnProperty.call(fsMap, pStr)) {
          return fsMap[pStr];
        }
        const norm = pStr.replace(/^\.\//, '');
        if (Object.prototype.hasOwnProperty.call(fsMap, norm)) {
          return fsMap[norm];
        }
        const base = path.basename(norm);
        if (Object.prototype.hasOwnProperty.call(fsMap, base)) {
          return fsMap[base];
        }
        return undefined;
      };

      const wantsStringEncoding = (options) => {
        if (typeof options === 'string') return true;
        if (options && typeof options === 'object' && typeof options.encoding === 'string') return true;
        return false;
      };

      try {
        fs.readFileSync = function clinchReadFileSync(filePath, options) {
          const hit = lookupFs(filePath);
          if (hit !== undefined) {
            return wantsStringEncoding(options) ? String(hit) : Buffer.from(String(hit), 'utf8');
          }
          return origReadFileSync.apply(this, arguments);
        };
        fs.existsSync = function clinchExistsSync(filePath) {
          if (lookupFs(filePath) !== undefined) {
            return true;
          }
          return origExistsSync.apply(this, arguments);
        };
        if (origPromisesReadFile) {
          fs.promises.readFile = async function clinchPromisesReadFile(filePath, options) {
            const hit = lookupFs(filePath);
            if (hit !== undefined) {
              return wantsStringEncoding(options) ? String(hit) : Buffer.from(String(hit), 'utf8');
            }
            return origPromisesReadFile.apply(this, arguments);
          };
        }
        nodeFsPatched = true;
      } catch (_) {}
    }

    return () => {
      if (datePatched) {
        globalThis.Date = OriginalDate;
      }
      if (randomPatched) {
        Math.random = origRandom;
      }
      if (cryptoPatched && globalThis.crypto && origGetRandomValues) {
        globalThis.crypto.getRandomValues = origGetRandomValues;
      }
      if (nodeRandomBytesPatched) {
        nodeCrypto.randomBytes = origRandomBytes;
      }
      if (nodeRandomUuidPatched) {
        nodeCrypto.randomUUID = origRandomUUID;
      }
      if (fetchPatched) {
        if (hadFetch) {
          globalThis.fetch = origFetch;
        } else {
          delete globalThis.fetch;
        }
      }
      if (nodeFsPatched) {
        fs.readFileSync = origReadFileSync;
        fs.existsSync = origExistsSync;
        if (origPromisesReadFile) {
          fs.promises.readFile = origPromisesReadFile;
        }
      }
      if (fsPatched) {
        if (hadClinchFs) {
          globalThis.__CLINCH_FS__ = origClinchFs;
        } else {
          delete globalThis.__CLINCH_FS__;
        }
      }
      for (let i = savedEnv.length - 1; i >= 0; i--) {
        const [k, had, val] = savedEnv[i];
        if (had) {
          process.env[k] = val;
        } else {
          delete process.env[k];
        }
      }
    };
  }
}

module.exports = { SeamController };
