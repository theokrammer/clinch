<?php
declare(strict_types=1);

require_once __DIR__ . '/../src/Worker.php';

use Autotest\PhpStanExtractor\Worker;

$worker = new Worker();

// 1. Ping test
$ping = $worker->handleRequest(['jsonrpc' => '2.0', 'id' => 1, 'method' => 'ping']);
assert(($ping['result']['status'] ?? '') === 'pong');

// 2. Class + method + advanced metadata extraction
$phpCode = <<<'PHP'
<?php
namespace App\Billing;

use App\Repo\InvoiceRepoInterface;

final class InvoiceProcessor
{
    private bool $initialized = false;

    private function __construct(private InvoiceRepoInterface $repo, private LoggerInterface $logger) {}

    public static function create(InvoiceRepoInterface $repo, LoggerInterface $logger): self
    {
        return new self($repo, $logger);
    }

    public function init(): void
    {
        $this->initialized = true;
    }

    public function process(int $a, int $b, int $c, array $items): bool
    {
        if (!$this->initialized) {
            return false;
        }
        if (($a > 0 && $b > 0) || $c > 10) {
            $first = $this->repo->find('A');
            $second = $this->repo->find('B');
        }
        if ($a + $b > $c) {
            $cfg = file_get_contents('app.conf');
        }
        try {
            foreach ($items as $it) {
                $this->repo->push($it);
            }
            $this->logger->dispatch(new InvoiceProcessed());
        } catch (\Throwable $e) {
            return false;
        }
        $this->logger->log('done');
        return true;
    }
}

function helper_fn(string $name): string
{
    return $name;
}
PHP;

$ext = $worker->handleRequest([
    'jsonrpc' => '2.0',
    'id' => 2,
    'method' => 'extract_file',
    'params' => ['file_path' => 'src/Billing/InvoiceProcessor.php', 'source_content' => $phpCode],
]);
$res = $ext['result'] ?? [];
assert($res['file'] === 'src/Billing/InvoiceProcessor.php');
assert(str_starts_with($res['impl_hash'], 'sha256:'));
assert(str_starts_with($res['public_contract_hash'], 'contract_sha256:'));

$proc = null;
$helper = null;
foreach ($res['targets'] as $t) {
    if ($t['id'] === 'App\\Billing\\InvoiceProcessor::process') {
        $proc = $t;
    }
    if ($t['id'] === 'App\\Billing\\helper_fn') {
        $helper = $t;
    }
}
assert($proc !== null);
assert($helper !== null && $helper['kind'] === 'function');
assert($proc['signature']['private_constructor'] === true);
assert(count($proc['signature']['static_factories']) === 1);
assert($proc['has_catch_block'] === true);
assert(in_array('InvoiceProcessed', $proc['emitted_events'], true));
assert(in_array('initialized', $proc['reads_props'], true));
assert(in_array('repo.push', $proc['sequential_mock_targets'], true));
assert(in_array('arith:a + b > c', $proc['relational_constraints'], true));
assert(in_array('compound:(a > 0&&b > 0)||c > 10', $proc['relational_constraints'], true));
assert(array_filter($proc['detected_side_effects'], fn($e) => $e['type'] === 'fs_read' && $e['target'] === 'fs.read:app.conf') !== []);
assert(array_filter($proc['mock_call_hints'], fn($h) => $h['target'] === 'repo.find' && $h['literal_args'] === ['A']) !== []);
assert(array_filter($proc['mock_call_hints'], fn($h) => $h['target'] === 'logger.log' && $h['unconditional'] === true) !== []);

// 3. Stdio process JSON-RPC 2.0 test via bin/phpstan-extractor
$bin = __DIR__ . '/../bin/phpstan-extractor';
$spec = [
    0 => ['pipe', 'r'],
    1 => ['pipe', 'w'],
    2 => ['pipe', 'w'],
];
$process = proc_open('php ' . escapeshellarg($bin), $spec, $pipes);
assert(is_resource($process));
fwrite($pipes[0], "{\"jsonrpc\":\"2.0\",\"id\":10,\"method\":\"ping\"}\n");
fwrite($pipes[0], "{bad json\n");
fwrite($pipes[0], "{\"jsonrpc\":\"2.0\",\"id\":11,\"method\":\"unknown_rpc\"}\n");
fclose($pipes[0]);

$out1 = json_decode((string)fgets($pipes[1]), true);
$out2 = json_decode((string)fgets($pipes[1]), true);
$out3 = json_decode((string)fgets($pipes[1]), true);
fclose($pipes[1]);
fclose($pipes[2]);
proc_close($process);

assert(($out1['result']['status'] ?? '') === 'pong');
assert(($out2['error']['code'] ?? 0) === -32700);
assert(($out3['error']['code'] ?? 0) === -32601);

// 4. Stages 2, 3b, 4, 5, 6: abstract classes, unset writes, higher-order returned_callable_params, cb_return, struct_sample
$advancedCode = <<<'PHP'
<?php
namespace App\Advanced;

use App\Dto\Outcome;

abstract class AbstractWorker
{
    private array $state = [];

    abstract public function handle(string $id): void;

    public function clear(): void
    {
        unset($this->state['active']);
    }

    /**
     * @param callable(string): Outcome $mapper
     */
    public function pipeline(
        callable $mapper,
        callable $pred,
        callable $fmt,
        $itemsFn,
        string $kv,
        string $braced,
    ): \Closure {
        if ($pred('x')) {
            $n = strlen($fmt('y'));
        }
        $c = count($itemsFn());
        explode(';', $kv);
        str_contains($kv, '=');
        str_contains($braced, '{');
        str_contains($braced, '}');
        explode(',', $braced);

        return static function (string $arg, int $limit = 2): bool {
            return $limit > 1 && $arg === 'yes';
        };
    }

    public function arrowFactory(): callable
    {
        return fn(int $n): int => $n > 10 ? $n : 0;
    }

    /**
     * @return callable(Outcome $o, int): void
     */
    public function docFactory(): callable
    {
        return $this->make();
    }
}
PHP;

$adv = $worker->handleRequest([
    'jsonrpc' => '2.0',
    'id' => 3,
    'method' => 'extract_file',
    'params' => ['file_path' => 'src/Advanced/AbstractWorker.php', 'source_content' => $advancedCode],
]);
$advTargets = $adv['result']['targets'] ?? [];
$byId = [];
foreach ($advTargets as $t) {
    $byId[$t['id']] = $t;
}
assert(!isset($byId['App\\Advanced\\AbstractWorker::handle']));
assert(isset($byId['App\\Advanced\\AbstractWorker::clear']));
assert($byId['App\\Advanced\\AbstractWorker::clear']['signature']['is_abstract'] === true);
assert(in_array('state', $byId['App\\Advanced\\AbstractWorker::clear']['writes_props'], true));

$pipe = $byId['App\\Advanced\\AbstractWorker::pipeline'];
assert(isset($pipe['line_range']) && is_array($pipe['line_range']) && count($pipe['line_range']) === 2);
assert($pipe['line_range'][0] >= 1 && $pipe['line_range'][1] >= $pipe['line_range'][0]);
assert($pipe['signature']['is_abstract'] === true);
assert(in_array('cb_return:App\\Dto\\Outcome', $pipe['signature']['parameters'][0]['constraints'], true));
assert(in_array('cb_return:bool', $pipe['signature']['parameters'][1]['constraints'], true));
assert(in_array('cb_return:string', $pipe['signature']['parameters'][2]['constraints'], true));
assert(in_array('cb_return:array', $pipe['signature']['parameters'][3]['constraints'], true));
assert(in_array('struct_sample:a=1;b=2', $pipe['signature']['parameters'][4]['constraints'], true));
assert(in_array('struct_sample:{a,b}', $pipe['signature']['parameters'][5]['constraints'], true));

assert(count($pipe['signature']['returned_callable_params']) === 2);
assert($pipe['signature']['returned_callable_params'][0]['name'] === 'arg');
assert(in_array('eq:yes', $pipe['signature']['returned_callable_params'][0]['constraints'], true));
assert(in_array('cmp:>:1', $pipe['signature']['returned_callable_params'][1]['constraints'], true));

$arrow = $byId['App\\Advanced\\AbstractWorker::arrowFactory'];
assert(count($arrow['signature']['returned_callable_params']) === 1);
assert(in_array('cmp:>:10', $arrow['signature']['returned_callable_params'][0]['constraints'], true));

$docF = $byId['App\\Advanced\\AbstractWorker::docFactory'];
assert(count($docF['signature']['returned_callable_params']) === 2);
assert($docF['signature']['returned_callable_params'][0]['name'] === 'o');
assert($docF['signature']['returned_callable_params'][0]['type'] === 'App\\Dto\\Outcome');
assert($docF['signature']['returned_callable_params'][1]['name'] === 'p1');
assert($docF['signature']['returned_callable_params'][1]['type'] === 'int');

echo "All phpstan-extractor worker tests passed!\n";
