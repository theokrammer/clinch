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

console.log('All ts-extractor worker tests passed!');
