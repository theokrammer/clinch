const fs = require('fs');
const path = require('path');
const Module = require('module');
const nodeModule = require('module');
const { pathToFileURL, fileURLToPath } = require('url');

const NON_PROXY_PROPS = new Set([
  'then',
  'catch',
  'finally',
  '$$typeof',
  'asymmetricMatch',
  'toJSON',
  'inspect',
  'nodeType',
  'stack',
  'cause',
  'errors',
  'matcherResult',
]);

function makeRecursiveStub(name, cache = new Map()) {
  if (cache.has(name)) {
    return cache.get(name);
  }
  let proxy;
  const target = function ClinchModuleStub() {};
  const handler = {
    get(_t, prop) {
      if (prop === '__esModule') return true;
      if (prop === 'default') return proxy;
      if (typeof prop === 'symbol') {
        if (prop === Symbol.iterator) {
          return function* () {};
        }
        if (prop === Symbol.asyncIterator) {
          return async function* () {};
        }
        if (prop === Symbol.toPrimitive) {
          return (hint) => (hint === 'number' ? 0 : 'clinch');
        }
        if (prop === Symbol.toStringTag) {
          return `ClinchStub(${name})`;
        }
        return undefined;
      }
      if (NON_PROXY_PROPS.has(prop)) {
        return undefined;
      }
      if (prop === 'message' || prop === 'name') return String(name);
      if (prop === 'valueOf') return () => 0;
      if (prop === 'toString') return () => 'clinch';
      if (prop === 'prototype') return _t.prototype;
      return makeRecursiveStub(`${name}.${String(prop)}`, cache);
    },
    apply(_t, _thisArg, _args) {
      return makeRecursiveStub(`${name}()`, cache);
    },
    construct(_t, _args) {
      return makeRecursiveStub(`new ${name}()`, cache);
    },
    has() {
      return true;
    },
  };
  proxy = new Proxy(target, handler);
  cache.set(name, proxy);
  return proxy;
}

function createModuleStub(specifier) {
  if (typeof specifier === 'string' && /(?:^|[:/])env$/.test(specifier)) {
    const envFn = (key, fallback) => {
      if (typeof key === 'string' && Object.prototype.hasOwnProperty.call(process.env, key)) {
        return process.env[key];
      }
      return fallback;
    };
    return {
      __esModule: true,
      env: envFn,
      default: envFn,
    };
  }
  return makeRecursiveStub(specifier || 'unknown');
}

function resolveLocalTsPath(basePath) {
  const candidates = [
    basePath,
    `${basePath}.ts`,
    `${basePath}.tsx`,
    `${basePath}.mts`,
    `${basePath}.cts`,
    `${basePath}.js`,
    basePath.replace(/\.js$/, '.ts'),
    basePath.replace(/\.mjs$/, '.mts'),
    path.join(basePath, 'index.ts'),
    path.join(basePath, 'index.tsx'),
    path.join(basePath, 'index.js'),
  ];
  for (const cand of candidates) {
    try {
      if (fs.existsSync(cand) && fs.statSync(cand).isFile()) {
        return cand;
      }
    } catch (_) {}
  }
  return null;
}

function findTypeScriptCompiler(projectRoot) {
  const candidates = [];
  if (projectRoot) {
    candidates.push(path.join(projectRoot, 'node_modules', 'typescript'));
    const pnpmDir = path.join(projectRoot, 'node_modules', '.pnpm');
    if (fs.existsSync(pnpmDir)) {
      try {
        for (const entry of fs.readdirSync(pnpmDir)) {
          if (entry.startsWith('typescript@')) {
            candidates.push(path.join(pnpmDir, entry, 'node_modules', 'typescript'));
          }
        }
      } catch (_) {}
    }
  }
  for (const cand of candidates) {
    try {
      if (fs.existsSync(cand)) {
        return require(cand);
      }
    } catch (_) {}
  }
  try {
    return require('typescript');
  } catch (_) {
    return null;
  }
}

function transpileTypeScriptToCjs(source, filename, tsCompiler) {
  if (tsCompiler && typeof tsCompiler.transpileModule === 'function') {
    const res = tsCompiler.transpileModule(source, {
      fileName: filename,
      compilerOptions: {
        module: tsCompiler.ModuleKind.CommonJS,
        target: tsCompiler.ScriptTarget.ES2022,
        jsx: tsCompiler.JsxEmit.React,
        esModuleInterop: true,
        allowSyntheticDefaultImports: true,
        experimentalDecorators: true,
        emitDecoratorMetadata: false,
        isolatedModules: false,
        inlineSourceMap: true,
        inlineSources: true,
      },
      reportDiagnostics: false,
    });
    return { code: res.outputText, format: 'commonjs' };
  }
  if (typeof nodeModule.stripTypeScriptTypes === 'function') {
    return {
      code: nodeModule.stripTypeScriptTypes(source, { mode: 'transform' }),
      format: 'module',
    };
  }
  return { code: source, format: 'commonjs' };
}

function extractImportedIdentifiers(source, specifier) {
  const names = new Set();
  const escaped = specifier.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const importRe = new RegExp(`import\\s+([^;]*?)\\s+from\\s+['"]${escaped}['"]`, 'g');
  let m;
  while ((m = importRe.exec(source)) !== null) {
    const clause = m[1].trim();
    const braceStart = clause.indexOf('{');
    const braceEnd = clause.lastIndexOf('}');
    if (braceStart >= 0 && braceEnd > braceStart) {
      for (const item of clause.slice(braceStart + 1, braceEnd).split(',')) {
        const clean = item.trim().replace(/^type\s+/, '');
        if (!clean) continue;
        const parts = clean.split(/\s+as\s+/);
        const exported = parts[0].trim();
        if (/^[A-Za-z_$][A-Za-z0-9_$]*$/.test(exported)) {
          names.add(exported);
        }
      }
    }
  }
  return Array.from(names);
}

class ModuleStubber {
  static _installed = false;
  static _esmInstalled = false;
  static _tsExtInstalled = false;
  static _stubbed = new Set();
  static _tsCompiler = null;
  static _projectRoot = process.cwd();

  static install(options = {}) {
    if (process.env.CLINCH_NO_MODULE_STUBS === '1') {
      return;
    }
    if (options.projectRoot) {
      ModuleStubber._projectRoot = path.resolve(options.projectRoot);
    }
    if (!ModuleStubber._tsCompiler) {
      ModuleStubber._tsCompiler = findTypeScriptCompiler(ModuleStubber._projectRoot);
    }
    globalThis.__CLINCH_MODULE_STUB__ = createModuleStub;

    if (!ModuleStubber._installed) {
      ModuleStubber._installed = true;
      const origResolveFilename = Module._resolveFilename;
      const origLoad = Module._load;

      Module._resolveFilename = function clinchResolveFilename(request, parent, isMain, opts) {
        try {
          return origResolveFilename.call(this, request, parent, isMain, opts);
        } catch (err) {
          if (err && err.code === 'MODULE_NOT_FOUND' && typeof request === 'string') {
            if (request.startsWith('.') || path.isAbsolute(request)) {
              const parentDir = parent && parent.filename ? path.dirname(parent.filename) : ModuleStubber._projectRoot;
              const base = path.isAbsolute(request) ? request : path.resolve(parentDir, request);
              const hit = resolveLocalTsPath(base);
              if (hit) {
                return hit;
              }
            }
            if (!request.startsWith('node:')) {
              ModuleStubber._stubbed.add(request);
              return `clinch-stub:${request}`;
            }
          }
          throw err;
        }
      };

      Module._load = function clinchLoad(request, parent, isMain) {
        if (typeof request === 'string' && request.startsWith('clinch-stub:')) {
          const spec = request.slice('clinch-stub:'.length);
          ModuleStubber._stubbed.add(spec);
          return createModuleStub(spec);
        }
        return origLoad.call(this, request, parent, isMain);
      };
    }

    if (options.registerTs && !ModuleStubber._tsExtInstalled) {
      ModuleStubber._tsExtInstalled = true;
      for (const ext of ['.ts', '.tsx', '.mts', '.cts']) {
        if (!Module._extensions[ext]) {
          Module._extensions[ext] = function clinchTsExtension(mod, filename) {
            const raw = fs.readFileSync(filename, 'utf8');
            const res = transpileTypeScriptToCjs(raw, filename, ModuleStubber._tsCompiler);
            if (res.format !== 'commonjs') {
              throw new Error(`Clinch: ${filename} requires ESM loader fallback`);
            }
            mod._compile(res.code, filename);
          };
        }
      }
    }

    if (options.registerTs && !ModuleStubber._esmInstalled && typeof nodeModule.registerHooks === 'function') {
      ModuleStubber._esmInstalled = true;
      const makeStubResolve = (specifier, context) => {
        ModuleStubber._stubbed.add(specifier);
        const parentParam = context.parentURL ? `&parent=${encodeURIComponent(context.parentURL)}` : '';
        return {
          url: `clinch-stub:///${encodeURIComponent(specifier)}?spec=${encodeURIComponent(specifier)}${parentParam}`,
          shortCircuit: true,
        };
      };
      nodeModule.registerHooks({
        resolve(specifier, context, nextResolve) {
          if (
            /^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(specifier)
            && !/^(?:file|data|node):/i.test(specifier)
            && !/^[a-zA-Z]:[\\/]/.test(specifier)
          ) {
            return makeStubResolve(specifier, context);
          }
          try {
            const res = nextResolve(specifier, context);
            if (res && res.url && !/^(?:file|data|node):/i.test(res.url)) {
              return makeStubResolve(specifier, context);
            }
            return res;
          } catch (err) {
            if (specifier.startsWith('.') && context.parentURL && context.parentURL.startsWith('file:')) {
              const base = path.resolve(path.dirname(fileURLToPath(context.parentURL)), specifier);
              const hit = resolveLocalTsPath(base);
              if (hit) {
                return { url: pathToFileURL(hit).href, shortCircuit: true };
              }
            }
            if (!specifier.startsWith('node:')) {
              return makeStubResolve(specifier, context);
            }
            throw err;
          }
        },
        load(url, context, nextLoad) {
          if (url.startsWith('clinch-stub:///')) {
            const u = new URL(url);
            const spec = u.searchParams.get('spec') || decodeURIComponent(u.pathname.slice(1));
            const parentUrl = u.searchParams.get('parent');
            let exportedNames = [];
            if (parentUrl && parentUrl.startsWith('file:')) {
              try {
                const parentSrc = fs.readFileSync(fileURLToPath(parentUrl), 'utf8');
                exportedNames = extractImportedIdentifiers(parentSrc, spec);
              } catch (_) {}
            }
            const lines = [
              `const __stub = globalThis.__CLINCH_MODULE_STUB__(${JSON.stringify(spec)});`,
              `export default __stub;`,
            ];
            for (const id of exportedNames) {
              if (id !== 'default') {
                lines.push(`export const ${id} = __stub[${JSON.stringify(id)}];`);
              }
            }
            return { format: 'module', source: lines.join('\n'), shortCircuit: true };
          }
          if (url.startsWith('file:') && /\.(?:tsx?|mts|cts)(?:\?|$)/.test(url)) {
            const filename = fileURLToPath(url);
            const raw = fs.readFileSync(filename, 'utf8');
            const res = transpileTypeScriptToCjs(raw, filename, ModuleStubber._tsCompiler);
            return { format: res.format, source: res.code, shortCircuit: true };
          }
          return nextLoad(url, context);
        },
      });
    }
  }

  static getStubbedModules() {
    return Array.from(ModuleStubber._stubbed).sort();
  }
}

const createSafeModuleStub = createModuleStub;

module.exports = { ModuleStubber, createModuleStub, createSafeModuleStub, makeRecursiveStub };
