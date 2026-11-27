const assert = require('assert');
const { Worker } = require('../src/Worker');

const worker = new Worker();

// Test 1: Ping
const pingRes = worker.handleRequest({ jsonrpc: '2.0', id: 1, method: 'ping' });
assert.strictEqual(pingRes.result.status, 'pong');
assert.strictEqual(pingRes.id, 1);

// Test 2: Extraction
const sampleTs = `
export class OrderService {
  constructor(public readonly gateway: PaymentGateway, private retries: number) {}

  public async charge(orderId: string, amount: number): Promise<boolean> {
    if (amount <= 0) {
      process.exit(1);
    }
    return true;
  }
}
`;

const extractRes = worker.handleRequest({
  jsonrpc: '2.0',
  id: 2,
  method: 'extract_file',
  params: {
    file_path: 'src/order.ts',
    source_content: sampleTs
  }
});

assert.strictEqual(extractRes.id, 2);
const r = extractRes.result;
assert.strictEqual(r.file, 'src/order.ts');
assert(r.impl_hash.startsWith('sha256:'));
assert(r.public_contract_hash.startsWith('contract_sha256:'));
assert.strictEqual(r.targets.length, 1);
assert.strictEqual(r.targets[0].id, 'OrderService.charge');
assert.strictEqual(r.targets[0].signature.constructor_args.length, 2);
assert.strictEqual(r.targets[0].signature.parameters.length, 2);
assert.strictEqual(r.targets[0].detected_side_effects[0].effect_type, 'unmockable_side_effect');
assert(r.dependencies['PaymentGateway'] !== undefined);

// Test 3: Advanced body metadata extraction (catch, events, relational, sequential mocks, reads/writes props)
const advTs = `
export class Channel {
  private connected = false;
  constructor(public readonly transport: TransportClient) {}

  public open(minMs: number, maxMs: number): void {
    if (minMs >= maxMs) {
      throw new Error('bad range');
    }
    this.connected = true;
    this.transport.emit('channel.opened');
  }

  public send(items: string[]): number {
    if (!this.connected) {
      return 0;
    }
    try {
      for (const it of items) {
        this.transport.push(it);
      }
    } catch (e) {
      return -1;
    }
    return items.length;
  }
}
`;
const advRes = worker.handleRequest({
  jsonrpc: '2.0',
  id: 3,
  method: 'extract_file',
  params: { file_path: 'src/channel.ts', source_content: advTs }
});
const openTgt = advRes.result.targets.find(t => t.id === 'Channel.open');
assert(openTgt.relational_constraints.includes('rel:minMs>=maxMs'));
assert(openTgt.emitted_events.includes('channel.opened'));
assert(openTgt.writes_props.includes('connected'));

const sendTgt = advRes.result.targets.find(t => t.id === 'Channel.send');
assert.strictEqual(sendTgt.has_catch_block, true);
assert(sendTgt.sequential_mock_targets.includes('transport.push'));
assert(sendTgt.reads_props.includes('connected'));

// Test 4: fs_read, linear arith, multi-clause compound & mock_call_hints
const hintsTs = `
export class Handler {
  constructor(private readonly repo: Repo, private readonly logger: Logger) {}
  public run(a: number, b: number, c: number): boolean {
    if ((a > 0 && b > 0) || c > 10) {
      this.repo.find('A');
    }
    if (a + b > c) {
      const cfg = fs.readFileSync('config.json', 'utf8');
    }
    this.logger.log('ok');
    return true;
  }
}
`;
const hintsRes = worker.handleRequest({
  jsonrpc: '2.0',
  id: 4,
  method: 'extract_file',
  params: { file_path: 'src/handler.ts', source_content: hintsTs }
});
const ht = hintsRes.result.targets[0];
assert(ht.detected_side_effects.some(e => e.effect_type === 'fs_read' && e.target === 'fs.read:config.json'));
assert(ht.relational_constraints.includes('arith:a + b > c'));
assert(ht.relational_constraints.includes('compound:(a > 0&&b > 0)||c > 10'));
assert(ht.mock_call_hints.some(h => h.target === 'repo.find' && JSON.stringify(h.literal_args) === '["A"]'));
assert(ht.mock_call_hints.some(h => h.target === 'logger.log' && h.unconditional === true));

// Test 5: Stage 1 (return new), Stage 2 (abstract class), Stage 3b (delete this.prop)
const stage123Ts = `
export abstract class AbstractRepo {
  private cache: Record<string, string> = {};
  public buildItem(name: string) {
    delete this.cache[name];
    return new ItemRecord(name);
  }
}

export function makeToken(id: string) {
  return new TokenValue(id);
}
`;
const s123Res = worker.handleRequest({
  jsonrpc: '2.0',
  id: 5,
  method: 'extract_file',
  params: { file_path: 'src/repo.ts', source_content: stage123Ts }
});
const buildItemT = s123Res.result.targets.find(t => t.id === 'AbstractRepo.buildItem');
assert.strictEqual(buildItemT.signature.is_abstract, true);
assert.strictEqual(buildItemT.signature.return_type, 'ItemRecord');
assert(buildItemT.writes_props.includes('cache'));

const makeTokenT = s123Res.result.targets.find(t => t.id === 'makeToken');
assert.strictEqual(makeTokenT.signature.is_abstract, false);
assert.strictEqual(makeTokenT.signature.return_type, 'TokenValue');

// Test 6: Stage 4 (curried & returned callable params), Stage 5 (cb_return), Stage 6 (struct_sample)
const stage456Ts = `
export const csrf = (opts?: CsrfOpts) => async (c: Context, next: Next) => {
  if (opts?.strict) {
    return c.req.method;
  }
  await next();
};

export function makeChecker(): (a: string, b: number) => boolean {
  return externalChecker;
}

export function runCallbacks(
  pred: (s: string) => boolean,
  fetchUser: (id: number) => Promise<User>,
  noop: (x: string) => Promise<void>,
  fmt: any,
  calc: unknown,
  iter: any
): void {
  if (pred('x')) {
    fetchUser(1);
    noop('y');
    const a = fmt(1).trim();
    const b = calc(2) + 5;
    for (const v of iter(3)) {
      console.log(a, b, v);
    }
  }
}

export function parseStructured(header: string, braced: string): void {
  if (header.includes('=')) {
    header.split(';');
  }
  if (braced.startsWith('{') && braced.endsWith('}')) {
    braced.split(',');
  }
}
`;
const s456Res = worker.handleRequest({
  jsonrpc: '2.0',
  id: 6,
  method: 'extract_file',
  params: { file_path: 'src/hof.ts', source_content: stage456Ts }
});

const csrfT = s456Res.result.targets.find(t => t.id === 'csrf');
assert(csrfT.signature.parameters[0].constraints.includes('prop:strict'));
assert.strictEqual(csrfT.signature.returned_callable_params.length, 2);
assert.strictEqual(csrfT.signature.returned_callable_params[0].name, 'c');
assert.strictEqual(csrfT.signature.returned_callable_params[0].type, 'Context');
assert(csrfT.signature.returned_callable_params[0].constraints.includes('prop:req'));
assert.strictEqual(csrfT.signature.returned_callable_params[1].name, 'next');

const checkerT = s456Res.result.targets.find(t => t.id === 'makeChecker');
assert.strictEqual(checkerT.signature.returned_callable_params.length, 2);
assert.strictEqual(checkerT.signature.returned_callable_params[0].type, 'string');
assert.strictEqual(checkerT.signature.returned_callable_params[1].type, 'number');

const cbT = s456Res.result.targets.find(t => t.id === 'runCallbacks');
assert(cbT.signature.parameters[0].constraints.includes('cb_return:boolean'));
assert(cbT.signature.parameters[1].constraints.includes('cb_return:User'));
assert(!cbT.signature.parameters[2].constraints.some(c => c.startsWith('cb_return:')));
assert(cbT.signature.parameters[3].constraints.includes('cb_return:string'));
assert(cbT.signature.parameters[4].constraints.includes('cb_return:number'));
assert(cbT.signature.parameters[5].constraints.includes('cb_return:array'));

const structT = s456Res.result.targets.find(t => t.id === 'parseStructured');
assert(structT.signature.parameters[0].constraints.includes('struct_sample:a=1;b=2'));
assert(structT.signature.parameters[1].constraints.includes('struct_sample:{a,b}'));

console.log('All ts-extractor worker tests passed!');

// Test 7: bottom-of-file export alias promotion + throw-guard struct sample hardening
const aliasTs = `
class Hono {
  run(a: string): string {
    if (a.includes('x')) { throw new Error('bad') }
    return a
  }
}
export { Hono as HonoBase }
`;
const aliasRes = worker.handleRequest({
  jsonrpc: '2.0',
  id: 7,
  method: 'extract_file',
  params: { file_path: 'src/hono.ts', source_content: aliasTs }
});
const aliasT = aliasRes.result.targets.find(t => t.id === 'HonoBase.run');
assert(aliasT, 'export { Hono as HonoBase } should rename Hono.run to HonoBase.run');
assert(!aliasT.signature.parameters[0].constraints.some(c => c.startsWith('struct_sample:')), 'throw-guard token must not seed struct_sample');
assert.deepStrictEqual(aliasT.line_range, [3, 6]);

// Test 8: JSDoc @param type inference + typeof type_guard without eq leak
const jsdocCode = `
class LuxLike {
  /**
   * @param {number} milliseconds
   * @param {Object} options
   * @param {string} options.weekSettings
   */
  static fromMillis(milliseconds, options = {}) {
    if (typeof milliseconds !== 'number') {
      throw new Error('bad');
    }
    return milliseconds;
  }
}
`;
const jsdocRes = worker.handleRequest({
  jsonrpc: '2.0',
  id: 8,
  method: 'extract_file',
  params: { file_path: 'src/datetime.js', source_content: jsdocCode }
});
const fromMillisT = jsdocRes.result.targets.find(t => t.id === 'LuxLike.fromMillis');
assert(fromMillisT);
assert.strictEqual(fromMillisT.signature.parameters[0].param_type, 'number');
assert(fromMillisT.signature.parameters[0].constraints.includes('type_guard:number'));
assert(!fromMillisT.signature.parameters[0].constraints.includes('eq:number'));
assert.strictEqual(fromMillisT.signature.parameters[1].param_type, 'object');

// Test 9: typed exported arrow functions (`export const x: Type = async (...) =>`)
const typedArrowTs = `
export const authHandler: RequestHandler = async (request: IRequest) => {
  return request;
};
export const fnTyped: (x: string) => number = (x) => {
  return x.length;
};
`;
const typedArrowRes = worker.handleRequest({
  jsonrpc: '2.0',
  id: 9,
  method: 'extract_file',
  params: { file_path: 'src/auth.ts', source_content: typedArrowTs }
});
assert(typedArrowRes.result.targets.find(t => t.id === 'authHandler'));
assert(typedArrowRes.result.targets.find(t => t.id === 'fnTyped'));
