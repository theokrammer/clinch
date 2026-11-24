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

echo "All phpstan-extractor worker tests passed!\n";
