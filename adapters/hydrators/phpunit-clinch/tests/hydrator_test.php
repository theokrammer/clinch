<?php
declare(strict_types=1);

namespace App\Billing {
    interface TaxRepo {
        public function getRate(string $country): float;
    }
    class PromotedService {
        public function __construct(private TaxRepo $taxRepo) {}
        public function getRate(string $country): float {
            return $this->taxRepo->getRate($country);
        }
    }
    interface MagicCallClient {
        public function __call(string $method, array $arguments);
    }
    class RefParamReceiver {
        public array $captured = [];
        public int $count = 0;
        public function __construct(array &$arr, int &$count = 0) {
            $arr['touched'] = true;
            $count = 7;
            $this->captured = $arr;
            $this->count = $count;
        }
    }

    class QueryBuilder {
        public array $steps = [];
        public function __construct(string $table) {
            $this->steps[] = "from:{$table}";
        }
        public static function table(string $table): self {
            return new self($table);
        }
        public function where(string $col, int $val): self {
            $this->steps[] = "where:{$col}={$val}";
            return $this;
        }
        public function limit(int $n): self {
            $this->steps[] = "limit:{$n}";
            return $this;
        }
        public function build(): string {
            return implode('|', $this->steps);
        }
    }

    class MagicPostTarget {
        public static function create(): self {
            return new self();
        }
        public function __call(string $name, array $args): string {
            return $name . ':' . implode(',', $args);
        }
    }

    function makeQueryBuilder(string $table): QueryBuilder {
        return new QueryBuilder($table);
    }

    enum CalcMode: string {
        case STANDARD = 'std';
        case FAST = 'fast';
    }

    abstract class AbstractCalculator {
        protected function __construct(protected int $base = 5) {}
        public static function fromBase(int $base): static {
            return new ConcreteCalculator($base, 2);
        }
        abstract protected function factor(): int;
        abstract public function label(string $prefix): string;
        public function compute(int $x): int {
            return ($x + $this->base) * $this->factor();
        }
    }

    class ConcreteCalculator extends AbstractCalculator {
        public function __construct(int $base = 10, private int $mult = 3) {
            parent::__construct($base);
        }
        public static function createWithMult(int $base, int $mult): self {
            return new self($base, $mult);
        }
        protected function factor(): int {
            return $this->mult;
        }
        public function label(string $prefix): string {
            return "{$prefix}:{$this->base}x{$this->mult}";
        }
    }

    abstract class AbstractTemplateWorker {
        protected string $tag;
        protected function __construct(string $tag = 'worker') {
            $this->tag = $tag;
        }
        abstract protected function computeBonus(int $x, string $mode = 'std'): int;
        abstract public static function kind(): string;
        abstract public function getSelf(): self;
        abstract public function getRepo(): TaxRepo;
        abstract public function getMode(): CalcMode;
        abstract public function notify(string $msg): void;
        abstract public function failHard(): never;
        public function describe(int $x): string {
            $this->notify('run');
            return $this->tag . ':' . ($x + $this->computeBonus($x)) . ':' . $this->getMode()->value;
        }
    }

    abstract readonly class AbstractReadonlyTemplate {
        public function __construct(public string $prefix) {}
        abstract protected function suffix(): string;
        public function render(): string {
            return $this->prefix . '-' . $this->suffix();
        }
    }
}

namespace Tests\Clinch {
    require_once __DIR__ . '/../src/Loader.php';
    require_once __DIR__ . '/../src/DtoHydrator.php';
    require_once __DIR__ . '/../src/MockBinder.php';
    require_once __DIR__ . '/../src/TargetInvoker.php';
    require_once __DIR__ . '/../src/OutcomeAsserter.php';
    require_once __DIR__ . '/../src/RecorderHook.php';
    require_once __DIR__ . '/../src/SeamController.php';
    require_once __DIR__ . '/../src/ClinchHydrator.php';

    use Clinch\Hydrator\ClinchHydrator;
    use Clinch\Hydrator\DtoHydrator;
    use Clinch\Hydrator\Loader;
    use Clinch\Hydrator\MockBinder;
    use Clinch\Hydrator\OutcomeAsserter;
    use Clinch\Hydrator\RecorderHook;
    use Clinch\Hydrator\SeamController;
    use Clinch\Hydrator\TargetInvoker;

    $errors = [];

    // 1. Test DtoHydrator
    echo "Testing DtoHydrator...\n";
    $dto = new DtoHydrator();
    try {
        assert($dto->hydrate(42) === 42);
        assert($dto->hydrate("foo") === "foo");
        assert($dto->hydrate("42", "int") === 42);
        assert($dto->hydrate("3.14", "float") === 3.14);
        assert($dto->hydrate("1", "bool") === true);

        $date = $dto->hydrate(['$type' => 'DateTimeImmutable', 'value' => '2024-01-01T00:00:00Z']);
        assert($date instanceof \DateTimeImmutable);
        $dateMutable = $dto->hydrate(['$type' => 'DateTime', 'value' => '2024-01-01T00:00:00.000Z']);
        assert($dateMutable instanceof \DateTime);
        assert($dateMutable->format('Y-m-d') === '2024-01-01');
        echo "  DtoHydrator basic tests passed\n";
    } catch (\Throwable $e) {
        $errors[] = "DtoHydrator failed: " . $e->getMessage();
        echo "  DtoHydrator FAILED: " . $e->getMessage() . "\n";
    }

    // 2. Test Loader
    echo "Testing Loader...\n";
    $loader = new Loader();
    try {
        $file = __DIR__ . '/../../../../conformance/profiles/php/php_constructor_promotion.clinch.json';
        $data = $loader->loadScenarioFile($file);
        assert(isset($data['targets'][0]['scenarios'][0]['mocks'][0]['target']));
        assert($data['targets'][0]['scenarios'][0]['mocks'][0]['target'] === 'taxRepo.getRate');
        echo "  Loader test passed (ref resolved)\n";
    } catch (\Throwable $e) {
        $errors[] = "Loader failed: " . $e->getMessage();
        echo "  Loader FAILED: " . $e->getMessage() . "\n";
    }

    // 3. Test MockBinder dynamic interface mock
    echo "Testing MockBinder...\n";
    interface EventBusInterface {
        public function dispatch(object $event): object;
    }
    class OrderDispatchedEvent {}
    interface TestService {
        public function calculate(int $x): int;
        public function checkRegex(string $str): bool;
        public function checkRange(int $val): bool;
        public function checkSubset(array $arr): bool;
        public function mutateObject(object $obj): void;
    }
    $mockBinder = new MockBinder($dto);
    try {
        $dummyTestCase = new class {};
        $mock = $mockBinder->createMockForService(TestService::class, [
            [
                'target' => 'service.calculate',
                'when_args' => [10],
                'returns' => [['return' => 42]],
            ],
            [
                'target' => 'service.checkRegex',
                'when_args' => [['$matcher' => 'regex', 'pattern' => '^[A-Z]{3}$']],
                'returns' => [['return' => true]],
            ],
            [
                'target' => 'service.checkRange',
                'when_args' => [['$matcher' => 'range', 'min' => 10, 'max' => 50]],
                'returns' => [['return' => true]],
            ],
            [
                'target' => 'service.checkSubset',
                'when_args' => [['$matcher' => 'subset', 'subset' => ['role' => 'admin']]],
                'returns' => [['return' => true]],
            ],
            [
                'target' => 'service.mutateObject',
                'mutate_args' => [0 => ['status' => 'verified']],
                'returns' => [['return' => null]],
            ],
        ], $dummyTestCase);

        $result = $mock->calculate(10);
        assert($result === 42);

        assert($mock->checkRegex('ABC') === true);
        assert($mock->checkRange(25) === true);
        assert($mock->checkSubset(['role' => 'admin', 'name' => 'Alice']) === true);

        $obj = (object)['status' => 'pending'];
        $mock->mutateObject($obj);
        assert($obj->status === 'verified');

        echo "  MockBinder dynamic mock test passed\n";
    } catch (\Throwable $e) {
        $errors[] = "MockBinder failed: " . $e->getMessage();
        echo "  MockBinder FAILED: " . $e->getMessage() . "\n";
    }

    // 4. Test TargetInvoker
    echo "Testing TargetInvoker...\n";
    class CalcTest {
        public function add(int $a, int $b): int {
            return $a + $b;
        }
    }
    $invoker = new TargetInvoker($dto);
    try {
        $res = $invoker->invokeTarget(CalcTest::class . '::add', [], ['a' => 3, 'b' => 4]);
        assert($res === 7);
        echo "  TargetInvoker basic test passed\n";
    } catch (\Throwable $e) {
        $errors[] = "TargetInvoker failed: " . $e->getMessage();
        echo "  TargetInvoker FAILED: " . $e->getMessage() . "\n";
    }

    // 5. Test OutcomeAsserter
    echo "Testing OutcomeAsserter...\n";
    $asserter = new OutcomeAsserter($dto);
    $testCase = new class {
        public function assertEquals($expected, $actual) {
            if ($expected != $actual) {
                throw new \AssertionError("Expected " . json_encode($expected) . ", got " . json_encode($actual));
            }
        }
    };
    try {
        $asserter->assertOutcome(42, null, ['outcome' => 'return', 'value' => 42], $testCase);
        $asserter->assertOutcome(null, new \InvalidArgumentException("bad arg"), [
            'outcome' => 'exception',
            'exception_type' => 'InvalidArgumentException',
            'message_contains' => 'bad'
        ], $testCase);
        echo "  OutcomeAsserter tests passed\n";
    } catch (\Throwable $e) {
        $errors[] = "OutcomeAsserter failed: " . $e->getMessage();
        echo "  OutcomeAsserter FAILED: " . $e->getMessage() . "\n";
    }

    // 6. Test ClinchHydrator end-to-end execution
    echo "Testing ClinchHydrator end-to-end...\n";
    $hydrator = new ClinchHydrator();
    $file = __DIR__ . '/../../../../conformance/profiles/php/php_constructor_promotion.clinch.json';
    $scenario = [
        'name' => 'promoted_readonly_repo_call',
        'mocks' => [
            ['$ref' => '#/fixtures/mock_tax_repo']
        ],
        'inputs' => ['country' => 'DE'],
        'expected' => [
            'outcome' => 'return',
            'type' => 'float',
            'value' => 0.19
        ]
    ];
    try {
        $hydrator->executeScenario($file, $scenario, $testCase);
        echo "  ClinchHydrator end-to-end test passed\n";

        $tempOutput = tempnam(sys_get_temp_dir(), 'clinch_rec_');
        $hydrator->executeScenario($file, $scenario, $testCase, ['record' => true, 'record_output' => $tempOutput]);
        assert(file_exists($tempOutput));
        $recordedData = json_decode(file_get_contents($tempOutput), true);
        assert($recordedData['outcome'] === 'return');
        assert($recordedData['value'] === 0.19);
        unlink($tempOutput);
        echo "  ClinchHydrator recording test passed\n";

        // 7. Test RecorderHook + DtoHydrator round-trip for immutable private-property objects (like Yiisoft\Router\Route)
        $recorder = new RecorderHook();
        $privateObj = new class('/users', ['HEAD']) {
            public function __construct(private string $pattern, private array $methods) {}
            public function getPattern(): string { return $this->pattern; }
            public function getMethods(): array { return $this->methods; }
        };
        $recordedObj = $recorder->recordOutcome($privateObj, null);
        $jsonRoundTrip = json_decode(json_encode($recordedObj), true);
        $hydratedObj = $dto->hydrate($jsonRoundTrip['value']);
        assert(is_object($hydratedObj));
        assert($hydratedObj->getPattern() === '/users');
        assert($hydratedObj->getMethods() === ['HEAD']);
        echo "  Private-property object record/hydrate round-trip passed\n";

        // 8. Test type-aware MockBinder + $setup_calls + variadic unpacking
        $mockResult = $mockBinder->createMockForService(TestService::class, [], $dummyTestCase);
        assert($mockResult instanceof TestService);

        $variadicObj = new class {
            public array $items = [];
            public function addItems(string ...$items): self {
                $clone = clone $this;
                $clone->items = array_merge($clone->items, $items);
                return $clone;
            }
        };
        $updatedVariadic = $dto->replaySetupCalls($variadicObj, [
            ['method' => 'addItems', 'args' => [['a', 'b']]]
        ]);
        assert($updatedVariadic->items === ['a', 'b']);
        echo "  PHP type-aware mock + variadic setup_calls passed\n";

        // 9. Test ClosureMarker record + OutcomeAsserter parity
        $objWithClosure = (object)['cb' => fn() => 'ok', 'label' => 'x'];
        $recClosure = $recorder->recordOutcome($objWithClosure, null);
        $recClosureDecoded = json_decode(json_encode($recClosure), true);
        $asserter->assertOutcome($objWithClosure, null, $recClosureDecoded, $testCase);
        echo "  ClosureMarker record/assert parity passed\n";

        // 10. Test MockBinder special types (DateTimeInterface, Throwable, readonly classes, final methods) + non-deterministic recording
        $dtMock = $mockBinder->createMockForService(\DateTimeInterface::class, [], $dummyTestCase);
        assert($dtMock instanceof \DateTimeInterface);
        $thrMock = $mockBinder->createMockForService(\Throwable::class, [], $dummyTestCase);
        assert($thrMock instanceof \Throwable);
        $splMock = $mockBinder->createMockForService(\SplFileInfo::class, [], $dummyTestCase);
        assert($splMock instanceof \SplFileInfo);
        $nonDetRec = $recorder->recordOutcome('random-token-123', null, true);
        assert(!array_key_exists('value', $nonDetRec));
        $asserter->assertOutcome('different-random-token-456', null, $nonDetRec, $testCase);
        echo "  Special types, final methods, and non-deterministic record/assert passed\n";

        // 11. Test SeamController + expected_events record/assert
        SeamController::apply([
            'clock_iso' => '2024-01-15T12:00:00+00:00',
            'rng_seed' => 42,
            'fs_files' => ['/etc/app.conf' => 'ok'],
            'env_vars' => ['CLINCH_TEST_VAR' => 'seeded'],
            'constants' => ['CLINCH_TEST_CONST' => ['host' => 'db']],
        ]);
        try {
            $frozenDt = $mockBinder->createMockForService(\DateTimeInterface::class, [], $dummyTestCase);
            assert($frozenDt->format('Y-m-d') === '2024-01-15');
            assert($_ENV['CLINCH_CLOCK_ISO'] === '2024-01-15T12:00:00+00:00');
            assert($_ENV['CLINCH_TEST_VAR'] === 'seeded');
            assert(getenv('CLINCH_TEST_VAR') === 'seeded');
            assert(defined('CLINCH_TEST_CONST') && constant('CLINCH_TEST_CONST')['host'] === 'db');
            assert(SeamController::$fsFiles['/etc/app.conf'] === 'ok');
        } finally {
            SeamController::restore();
        }
        assert(!isset($_ENV['CLINCH_CLOCK_ISO']));
        assert(!isset($_ENV['CLINCH_TEST_VAR']));
        assert(getenv('CLINCH_TEST_VAR') === false);

        $evRec = $recorder->recordOutcome('ok', null, false, [['name' => 'OrderPlaced']]);
        assert($evRec['expected_events'] === [['name' => 'OrderPlaced']]);
        $asserter->assertOutcome('ok', null, $evRec, $testCase, [['name' => 'OrderPlaced']]);

        // 12. Sequential dynamic mock return progression & unconfigured dispatch capture
        $seqMock = $mockBinder->createMockForService(TestService::class, [[
            'target' => 'service.calculate',
            'returns' => [['return' => 10], ['return' => 20], ['return' => 30]],
        ]], $dummyTestCase);
        assert($seqMock->calculate(1) === 10);
        assert($seqMock->calculate(1) === 20);
        assert($seqMock->calculate(1) === 30);
        assert($seqMock->calculate(1) === 30);

        $mockCapableTestCase = new class {
            public function any(): string { return 'any'; }
            public function exactly(int $n): string { return 'exactly_' . $n; }
            public function createMock(string $iface): object {
                return new class implements \Tests\Clinch\EventBusInterface {
                    private array $callbacks = [];
                    private ?string $pendingMethod = null;
                    public function expects($m): self { return $this; }
                    public function method(string $name): self { $this->pendingMethod = $name; return $this; }
                    public function willReturnCallback(callable $cb): self {
                        if ($this->pendingMethod !== null) { $this->callbacks[$this->pendingMethod] = $cb; }
                        return $this;
                    }
                    public function willReturnSelf(): self { return $this; }
                    public function willReturn($v): self { return $this; }
                    public function dispatch(object $event): object {
                        return isset($this->callbacks['dispatch'])
                            ? ($this->callbacks['dispatch'])($event)
                            : $event;
                    }
                };
            }
        };
        $mockBinder->resetCapturedEvents();
        $evBus = $mockBinder->createMockForService(EventBusInterface::class, [], $mockCapableTestCase);
        $evObj = new OrderDispatchedEvent();
        $retEv = $evBus->dispatch($evObj);
        assert($retEv === $evObj);
        assert($mockBinder->getCapturedEvents() === [['name' => 'OrderDispatchedEvent']]);
        $mockBinder->resetCapturedEvents();

        echo "  SeamController, sequential dynamic mock & expected_events tests passed\n";

        // 13. Test SeamController stream wrappers, multi-spec when_args & event payloads
        SeamController::apply([
            'fs_files' => ['app.conf' => 'port=8080'],
            'http_responses' => ['api/status' => ['status' => 200, 'body' => ['ok' => true]]],
        ]);
        try {
            assert(file_exists('clinch-fs://app.conf'));
            assert(file_get_contents('clinch-fs://app.conf') === 'port=8080');
            assert(file_get_contents('clinch-http://api/status') === '{"ok":true}');
        } finally {
            SeamController::restore();
        }
        assert(!in_array('clinch-fs', stream_get_wrappers(), true));

        $whenMock = $mockBinder->createMockForService(TestService::class, [
            ['target' => 'svc.calculate', 'when_args' => [1], 'returns' => [['return' => 100]]],
            ['target' => 'svc.calculate', 'when_args' => [2], 'returns' => [['return' => 200]]],
        ], $dummyTestCase);
        assert($whenMock->calculate(1) === 100);
        assert($whenMock->calculate(2) === 200);

        $evPayloadRec = $recorder->recordOutcome('ok', null, false, [['name' => 'OrderPaid', 'payload' => ['ORD-1', 50]]]);
        assert($evPayloadRec['expected_events'][0]['payload'] === ['ORD-1', 50]);
        $asserter->assertOutcome('ok', null, $evPayloadRec, $testCase, [['name' => 'OrderPaid', 'payload' => ['ORD-1', 50]]]);
        $threwPayload = false;
        try {
            $asserter->assertOutcome('ok', null, $evPayloadRec, $testCase, [['name' => 'OrderPaid', 'payload' => ['WRONG']]]);
        } catch (\AssertionError) {
            $threwPayload = true;
        }
        assert($threwPayload);

        // 14. Test MagicCallClient (__call redeclaration) and pass-by-reference constructor args
        $magicMock = $mockBinder->createMockForService(\App\Billing\MagicCallClient::class, [
            ['target' => 'client.ping', 'returns' => [['return' => 'pong']]],
        ], $dummyTestCase);
        assert($magicMock instanceof \App\Billing\MagicCallClient);
        assert($magicMock->ping() === 'pong');

        $refCls = new \ReflectionClass(\App\Billing\RefParamReceiver::class);
        $prevErr = error_reporting(E_ALL);
        $warns = [];
        set_error_handler(static function (int $severity, string $msg) use (&$warns): bool {
            $warns[] = $msg;
            return true;
        });
        try {
            $refArgs = $dto->hydrateMethodArgs($refCls->getConstructor(), [[]]);
            $refObj = $refCls->newInstanceArgs($refArgs);
        } finally {
            restore_error_handler();
            error_reporting($prevErr);
        }
        assert($warns === [], 'Unexpected warning during pass-by-reference hydration: ' . implode('; ', $warns));
        assert($refObj->captured === ['touched' => true] && $refObj->count === 7);

        echo "  PHP stream seams, multi-spec when_args, __call mock, ref params & event payload tests passed\n";

        // 15. Stage 1: post_calls chaining on returned builder/object, standalone fn, __call & break
        $fullInvoker = new TargetInvoker($dto, $mockBinder);
        $postChainResult = $fullInvoker->invokeTarget(
            \App\Billing\QueryBuilder::class . '::table',
            [],
            ['table' => 'users'],
            [],
            null,
            null,
            [
                ['method' => 'where', 'args' => ['col' => 'id', 'val' => '42']],
                ['method' => 'limit', 'args' => [5]],
                ['method' => 'build', 'args' => []],
                ['method' => 'ignoredAfterScalar', 'args' => []],
            ]
        );
        assert($postChainResult === 'from:users|where:id=42|limit:5');

        $fnPostResult = $fullInvoker->invokeTarget(
            'App\\Billing\\makeQueryBuilder',
            [],
            ['orders'],
            [],
            null,
            null,
            [
                ['method' => 'limit', 'args' => [3]],
                ['method' => 'build', 'args' => []],
            ]
        );
        assert($fnPostResult === 'from:orders|limit:3');

        $magicPostResult = $fullInvoker->invokeTarget(
            \App\Billing\MagicPostTarget::class . '::create',
            [],
            [],
            [],
            null,
            null,
            [['method' => 'ping', 'args' => ['a', 'b']]]
        );
        assert($magicPostResult === 'ping:a,b');

        $stopEarlyResult = $fullInvoker->invokeTarget(
            \App\Billing\QueryBuilder::class . '::table',
            [],
            ['users'],
            [],
            null,
            null,
            [
                ['method' => 'nonExistent', 'args' => []],
                ['method' => 'build', 'args' => []],
            ]
        );
        assert($stopEarlyResult instanceof \App\Billing\QueryBuilder);

        // 16. Stage 2a: concrete_class instantiating concrete subclass for abstract base & abstract methods
        $absConcreteCompute = $fullInvoker->invokeTarget(
            \App\Billing\AbstractCalculator::class . '::compute',
            [10, 4],
            ['x' => 2],
            [],
            null,
            null,
            [],
            \App\Billing\ConcreteCalculator::class
        );
        assert($absConcreteCompute === 48); // (2 + 10) * 4

        $absConcreteAbstractMethod = $fullInvoker->invokeTarget(
            \App\Billing\AbstractCalculator::class . '::label',
            [7, 3],
            ['prefix' => 'P'],
            [],
            null,
            null,
            [],
            \App\Billing\ConcreteCalculator::class
        );
        assert($absConcreteAbstractMethod === 'P:7x3');

        $absFactoryOnConcrete = $fullInvoker->invokeTarget(
            \App\Billing\AbstractCalculator::class . '::compute',
            [],
            ['x' => 1],
            [],
            null,
            ['method' => 'createWithMult', 'args' => ['base' => 4, 'mult' => 5]],
            [],
            \App\Billing\ConcreteCalculator::class
        );
        assert($absFactoryOnConcrete === 25); // (1 + 4) * 5

        $absFactoryOnBase = $fullInvoker->invokeTarget(
            \App\Billing\AbstractCalculator::class . '::compute',
            [],
            ['x' => 3],
            [],
            null,
            ['method' => 'fromBase', 'args' => ['base' => 6]],
            [],
            \App\Billing\ConcreteCalculator::class
        );
        assert($absFactoryOnBase === 18); // (3 + 6) * 2

        // 17. Stage 2b: Abstract class without concrete_class using MockBinder::createConcreteAbstractInstance
        $absWorker = $mockBinder->createConcreteAbstractInstance(\App\Billing\AbstractTemplateWorker::class, ['custom']);
        assert($absWorker instanceof \App\Billing\AbstractTemplateWorker);
        assert(str_starts_with(get_class($absWorker), 'ClinchConcrete_'));
        assert($absWorker->describe(10) === 'custom:10:std');
        assert($absWorker->getSelf() === $absWorker);
        assert($absWorker->getRepo() instanceof \App\Billing\TaxRepo);
        assert($absWorker->getMode() === \App\Billing\CalcMode::STANDARD);
        assert($absWorker::kind() === '');

        $absReadonly = $mockBinder->createConcreteAbstractInstance(\App\Billing\AbstractReadonlyTemplate::class, ['ro']);
        assert($absReadonly instanceof \App\Billing\AbstractReadonlyTemplate);
        assert($absReadonly->render() === 'ro-');

        $absTemplateViaInvoker = $fullInvoker->invokeTarget(
            \App\Billing\AbstractTemplateWorker::class . '::describe',
            ['inv'],
            ['x' => 7]
        );
        assert($absTemplateViaInvoker === 'inv:7:std');

        // Verify RecorderHook records ClinchConcrete_ return value normally (not treated as opaque mock)
        $recConcrete = $recorder->recordOutcome($absWorker, null);
        assert($recConcrete['outcome'] === 'return');
        assert(array_key_exists('value', $recConcrete));

        // 18. End-to-end ClinchHydrator with post_calls, concrete_class, and abstract template class
        $tempScenarioFile = tempnam(sys_get_temp_dir(), 'clinch_stage12_');
        $docPayload = [
            'version' => '1.0',
            'targets' => [
                [
                    'id' => \App\Billing\QueryBuilder::class . '::table',
                    'signature' => [
                        'params' => [['name' => 'table', 'type' => 'string']],
                        'constructor_args' => [],
                    ],
                    'scenarios' => [
                        [
                            'name' => 'builder_post_calls_e2e',
                            'inputs' => ['table' => 'items'],
                            'post_calls' => [
                                ['method' => 'where', 'args' => ['col' => 'qty', 'val' => 9]],
                                ['method' => 'build', 'args' => []],
                            ],
                            'expected' => [
                                'outcome' => 'return',
                                'type' => 'string',
                                'value' => 'from:items|where:qty=9',
                            ],
                        ],
                    ],
                ],
                [
                    'id' => \App\Billing\AbstractCalculator::class . '::compute',
                    'signature' => [
                        'params' => [['name' => 'x', 'type' => 'int']],
                        'constructor_args' => [
                            ['name' => 'base', 'type' => 'int', 'default_value' => 5],
                        ],
                    ],
                    'scenarios' => [
                        [
                            'name' => 'abstract_with_concrete_class_e2e',
                            'concrete_class' => 'ConcreteCalculator',
                            'constructor_overrides' => ['base' => 8],
                            'inputs' => ['x' => 2],
                            'expected' => [
                                'outcome' => 'return',
                                'type' => 'integer',
                                'value' => 30, // (2 + 8) * 3
                            ],
                        ],
                    ],
                ],
                [
                    'id' => \App\Billing\AbstractTemplateWorker::class . '::describe',
                    'signature' => [
                        'params' => [['name' => 'x', 'type' => 'int']],
                        'constructor_args' => [
                            ['name' => 'tag', 'type' => 'string', 'default_value' => 'worker'],
                        ],
                    ],
                    'scenarios' => [
                        [
                            'name' => 'abstract_without_concrete_class_e2e',
                            'constructor_overrides' => ['tag' => 'e2e'],
                            'inputs' => ['x' => 4],
                            'expected' => [
                                'outcome' => 'return',
                                'type' => 'string',
                                'value' => 'e2e:4:std',
                            ],
                        ],
                    ],
                ],
            ],
        ];
        file_put_contents($tempScenarioFile, json_encode($docPayload, JSON_PRETTY_PRINT));
        try {
            $hydrator->executeScenario($tempScenarioFile, $docPayload['targets'][0]['scenarios'][0], $testCase, [
                'target_id' => $docPayload['targets'][0]['id'],
            ]);
            $hydrator->executeScenario($tempScenarioFile, $docPayload['targets'][1]['scenarios'][0], $testCase, [
                'target_id' => $docPayload['targets'][1]['id'],
            ]);
            $hydrator->executeScenario($tempScenarioFile, $docPayload['targets'][2]['scenarios'][0], $testCase, [
                'target_id' => $docPayload['targets'][2]['id'],
            ]);
        } finally {
            @unlink($tempScenarioFile);
        }

        echo "  Stage 1 (post_calls) & Stage 2 (concrete_class / abstract instance) tests passed\n";

        // 19. PHP resource return handling (e.g. Request::getContent(true) stream)
        $stream1 = fopen('php://memory', 'r');
        $stream2 = fopen('php://memory', 'r');
        assert($stream1 !== false && $stream2 !== false);
        try {
            $resRec = $recorder->recordOutcome($stream1, null);
            assert($resRec['outcome'] === 'return');
            assert($resRec['type'] === 'resource');
            assert(!array_key_exists('value', $resRec));
            $asserter->assertOutcome($stream2, null, $resRec, $testCase);
        } finally {
            fclose($stream1);
            fclose($stream2);
        }
        echo "  PHP resource record/assert tests passed\n";

        // 20. PHPDoc array ctor arg fallback + internal-final class guard
        if (class_exists('Uri\\WhatWg\\Url')) {
            $u1 = $mockBinder->synthesizeDefaultForType('Uri\\WhatWg\\Url');
            $u2 = $dto->hydrate(['$type' => 'Uri\\WhatWg\\Url']);
            assert($u1 instanceof \Uri\WhatWg\Url);
            assert($u2 instanceof \Uri\WhatWg\Url);
        }
        $phpdocArrCls = new class(['GET']) {
            public array $methods;
            public function __construct(array $methods) { $this->methods = $methods; }
            public function getMethods(): array { return $this->methods; }
        };
        $clsName = get_class($phpdocArrCls);
        $tempPhpdocFile = tempnam(sys_get_temp_dir(), 'clinch_phpdoc_') . '.json';
        file_put_contents($tempPhpdocFile, json_encode([
            'version' => '1.0',
            'language' => 'php',
            'targets' => [[
                'id' => $clsName . '::getMethods',
                'type' => 'method',
                'signature' => [
                    'constructor_args' => [['name' => 'methods', 'type' => 'string[]']],
                    'params' => [],
                    'return_type' => 'array',
                ],
                'scenarios' => [[
                    'name' => 'phpdoc_string_arr_ctor',
                    'inputs' => [],
                    'expected' => ['outcome' => 'return', 'value' => ['GET']],
                ]],
            ]],
        ]));
        try {
            $hydrator->executeScenario($tempPhpdocFile, ['name' => 'phpdoc_string_arr_ctor'], $testCase);
        } finally {
            @unlink($tempPhpdocFile);
        }
        echo "  PHPDoc array ctor fallback & internal-final guard tests passed\n";

        $tempStubFile = sys_get_temp_dir() . '/clinch_missing_dep_' . uniqid() . '.php';
        $tempStubJson = sys_get_temp_dir() . '/clinch_missing_dep_' . uniqid() . '.json';
        try {
            file_put_contents($tempStubFile, "<?php\nnamespace ClinchMissingDepDemo;\nclass Consumer {\n    public function run(string \$x): string {\n        \$helper = new \\Missing\\Vendor\\MissingHelper(\$x);\n        \$helper->ping();\n        return 'ok:' . \$x;\n    }\n}\n");
            require_once $tempStubFile;
            file_put_contents($tempStubJson, json_encode([
                'version' => '1.0',
                'language' => 'php',
                'source' => ['file' => $tempStubFile, 'language' => 'php'],
                'targets' => [[
                    'id' => 'ClinchMissingDepDemo\\Consumer::run',
                    'type' => 'method',
                    'signature' => [
                        'constructor_args' => [],
                        'params' => [['name' => 'x', 'type' => 'string']],
                        'return_type' => 'string',
                    ],
                    'scenarios' => [[
                        'name' => 'missing_dep_default',
                        'inputs' => ['hello'],
                        'mocks' => [],
                        'expected' => ['outcome' => 'return', 'value' => 'ok:hello'],
                    ]],
                ]],
            ]));
            $beforeLoaders = count(spl_autoload_functions() ?: []);
            $hydrator->executeScenario($tempStubJson, ['name' => 'missing_dep_default'], $testCase);
            $afterLoaders = count(spl_autoload_functions() ?: []);
            if ($afterLoaders !== $beforeLoaders) {
                throw new \RuntimeException("Fallback autoloader leaked: before={$beforeLoaders}, after={$afterLoaders}");
            }
            if (class_exists('\\Missing\\Vendor\\NotLoadedAfter')) {
                throw new \RuntimeException('Fallback autoloader still active after executeScenario');
            }
        } finally {
            @unlink($tempStubFile);
            @unlink($tempStubJson);
        }
        echo "  PHP missing-class fallback autoloader test passed\n";

        // 21. Mock trace, throw_site & PCOV coverage capture in record mode
        $covSrc = sys_get_temp_dir() . '/clinch_cov_sample_' . uniqid() . '.php';
        $covJson = sys_get_temp_dir() . '/clinch_cov_sample_' . uniqid() . '.clinch.json';
        $covStaging = str_replace('.clinch.json', '.clinch.staging.json', $covJson);
        try {
            file_put_contents($covSrc, "<?php\nnamespace ClinchCovDemo;\ninterface Dep {\n    public function check(int \$v): bool;\n}\nclass Worker {\n    public function __construct(private Dep \$dep) {}\n    public function run(int \$x): int {\n        if (\$x < 0) {\n            throw new \\InvalidArgumentException('neg');\n        }\n        if (\$this->dep->check(\$x)) {\n            return \$x * 2;\n        }\n        return \$x;\n    }\n}\n");
            require_once $covSrc;
            file_put_contents($covJson, json_encode([
                'schema_version' => '1.0',
                'source' => ['file' => $covSrc, 'content_hash' => 'sha256:1', 'analyzer' => 'test'],
                'targets' => [[
                    'id' => 'ClinchCovDemo\\Worker::run',
                    'kind' => 'method',
                    'signature' => [
                        'constructor_args' => [['name' => 'dep', 'type' => 'ClinchCovDemo\\Dep']],
                        'parameters' => [['name' => 'x', 'type' => 'int']],
                        'return_type' => 'int',
                    ],
                    'scenarios' => [
                        [
                            'name' => 'neg_throws',
                            'inputs' => ['x' => -1],
                            'mocks' => [],
                            'expected' => ['outcome' => 'return'],
                        ],
                        [
                            'name' => 'dep_true',
                            'inputs' => ['x' => 5],
                            'mocks' => [['target' => 'dep.check', 'when_args' => [], 'returns' => [['return' => true]]]],
                            'expected' => ['outcome' => 'return'],
                        ],
                    ],
                ]],
            ]));
            $hydrator->executeScenario($covJson, [
                'name' => 'neg_throws',
                'inputs' => ['x' => -1],
                'mocks' => [],
                'expected' => ['outcome' => 'return'],
            ], $testCase, ['record' => true, 'coverage' => true]);
            $hydrator->executeScenario($covJson, [
                'name' => 'dep_true',
                'inputs' => ['x' => 5],
                'mocks' => [['target' => 'dep.check', 'when_args' => [], 'returns' => [['return' => true]]]],
                'expected' => ['outcome' => 'return'],
            ], $testCase, ['record' => true, 'coverage' => true]);
            $staged = json_decode((string)file_get_contents($covStaging), true);
            assert(is_array($staged) && count($staged) === 2);
            assert(($staged[0]['throw_site'] ?? null) !== null && str_ends_with((string)$staged[0]['throw_site'], ':10'));
            assert(($staged[1]['mock_trace']['ClinchCovDemo\\Dep::check'] ?? 0) === 1);
            if (function_exists('pcov\\start') && (bool)ini_get('pcov.enabled')) {
                assert(($staged[1]['coverage']['driver'] ?? '') === 'pcov');
                assert(!empty($staged[1]['coverage']['lines']));
            }
        } finally {
            @unlink($covSrc);
            @unlink($covJson);
            @unlink($covStaging);
        }
        echo "  PHP mock_trace, throw_site & coverage capture tests passed\n";

        // 22. Superglobal ($_SERVER) snapshot/restore isolation across scenarios
        $origHost = $_SERVER['HTTP_HOST'] ?? null;
        $sgSrc = sys_get_temp_dir() . '/clinch_sg_' . uniqid() . '.php';
        $sgJson = sys_get_temp_dir() . '/clinch_sg_' . uniqid() . '.clinch.json';
        try {
            file_put_contents($sgSrc, "<?php\nnamespace ClinchSgDemo;\nclass ReqState {\n    public function setHost(string \$h): string {\n        \$_SERVER['HTTP_HOST'] = \$h;\n        return \$_SERVER['HTTP_HOST'];\n    }\n    public function getHost(): ?string {\n        return \$_SERVER['HTTP_HOST'] ?? null;\n    }\n}\n");
            require_once $sgSrc;
            file_put_contents($sgJson, json_encode([
                'schema_version' => '1.0',
                'source' => ['file' => $sgSrc, 'content_hash' => 'sha256:sg', 'analyzer' => 'test'],
                'targets' => [
                    [
                        'id' => 'ClinchSgDemo\\ReqState::setHost',
                        'kind' => 'method',
                        'signature' => [
                            'constructor_args' => [],
                            'parameters' => [['name' => 'h', 'type' => 'string']],
                            'return_type' => 'string',
                        ],
                        'scenarios' => [[
                            'name' => 'mutate_host',
                            'inputs' => ['h' => 'leaked.example.test'],
                            'expected' => ['outcome' => 'return', 'value' => 'leaked.example.test'],
                        ]],
                    ],
                    [
                        'id' => 'ClinchSgDemo\\ReqState::getHost',
                        'kind' => 'method',
                        'signature' => [
                            'constructor_args' => [],
                            'parameters' => [],
                            'return_type' => '?string',
                        ],
                        'scenarios' => [[
                            'name' => 'read_host',
                            'inputs' => [],
                            'expected' => ['outcome' => 'return', 'value' => $origHost],
                        ]],
                    ],
                ],
            ]));
            $hydrator->executeScenario($sgJson, [
                'name' => 'mutate_host',
                'inputs' => ['h' => 'leaked.example.test'],
                'expected' => ['outcome' => 'return', 'value' => 'leaked.example.test'],
            ], $testCase, ['target_id' => 'ClinchSgDemo\\ReqState::setHost']);
            $hydrator->executeScenario($sgJson, [
                'name' => 'read_host',
                'inputs' => [],
                'expected' => ['outcome' => 'return', 'value' => $origHost],
            ], $testCase, ['target_id' => 'ClinchSgDemo\\ReqState::getHost']);
            assert(($_SERVER['HTTP_HOST'] ?? null) === $origHost);
        } finally {
            @unlink($sgSrc);
            @unlink($sgJson);
        }
        echo "  PHP superglobal snapshot/restore isolation test passed\n";

        // Skipped scenario replay calls markTestSkipped() on the testCase
        $skipRecorder = new class {
            public ?string $skippedReason = null;
            public function markTestSkipped(string $msg = ''): void {
                $this->skippedReason = $msg;
            }
        };
        $hydrator->executeScenario($sgJson, [
            'name' => 'read_host',
            'skipped' => true,
            'skip_reason' => 'unrecordable_in_sandbox',
            'inputs' => [],
            'expected' => ['outcome' => 'return'],
        ], $skipRecorder, ['target_id' => 'ClinchSgDemo\\ReqState::getHost']);
        assert($skipRecorder->skippedReason === 'unrecordable_in_sandbox');
        echo "  PHP skipped scenario replay test passed\n";
    } catch (\Throwable $e) {
        $errors[] = "ClinchHydrator end-to-end failed: " . $e->getMessage();
        echo "  ClinchHydrator end-to-end FAILED: " . get_class($e) . ": " . $e->getMessage() . "\n";
        echo "  Trace: " . $e->getTraceAsString() . "\n";
    }

    if (!empty($errors)) {
        echo "\n=== ERRORS SUMMARY ===\n";
        foreach ($errors as $err) {
            echo "- " . $err . "\n";
        }
        exit(1);
    } else {
        echo "\nALL PHP RUNTIME TESTS PASSED!\n";
        exit(0);
    }
}
