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

function makeSafeStub(name = 'stub', cache = new Map()) {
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
      return makeSafeStub(`${name}.${String(prop)}`, cache);
    },
    apply(_t, _thisArg, _args) {
      return makeSafeStub(`${name}()`, cache);
    },
    construct(_t, _args) {
      return makeSafeStub(`new ${name}()`, cache);
    },
    has() {
      return true;
    },
  };
  proxy = new Proxy(target, handler);
  cache.set(name, proxy);
  return proxy;
}

module.exports = makeSafeStub('clinch-stub');
