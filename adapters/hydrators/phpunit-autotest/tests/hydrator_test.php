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
}

namespace Tests\Autotest {
    require_once __DIR__ . '/../src/Loader.php';
    require_once __DIR__ . '/../src/DtoHydrator.php';
    require_once __DIR__ . '/../src/MockBinder.php';
    require_once __DIR__ . '/../src/TargetInvoker.php';
    require_once __DIR__ . '/../src/OutcomeAsserter.php';
    require_once __DIR__ . '/../src/RecorderHook.php';
    require_once __DIR__ . '/../src/SeamController.php';
    require_once __DIR__ . '/../src/AutotestHydrator.php';

    use Autotest\Hydrator\AutotestHydrator;
    use Autotest\Hydrator\DtoHydrator;
    use Autotest\Hydrator\Loader;
    use Autotest\Hydrator\MockBinder;
    use Autotest\Hydrator\OutcomeAsserter;
    use Autotest\Hydrator\RecorderHook;
    use Autotest\Hydrator\SeamController;
    use Autotest\Hydrator\TargetInvoker;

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
        $file = __DIR__ . '/../../../../conformance/profiles/php/php_constructor_promotion.autotest.json';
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

    // 6. Test AutotestHydrator end-to-end execution
    echo "Testing AutotestHydrator end-to-end...\n";
    $hydrator = new AutotestHydrator();
    $file = __DIR__ . '/../../../../conformance/profiles/php/php_constructor_promotion.autotest.json';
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
        echo "  AutotestHydrator end-to-end test passed\n";

        $tempOutput = tempnam(sys_get_temp_dir(), 'autotest_rec_');
        $hydrator->executeScenario($file, $scenario, $testCase, ['record' => true, 'record_output' => $tempOutput]);
        assert(file_exists($tempOutput));
        $recordedData = json_decode(file_get_contents($tempOutput), true);
        assert($recordedData['outcome'] === 'return');
        assert($recordedData['value'] === 0.19);
        unlink($tempOutput);
        echo "  AutotestHydrator recording test passed\n";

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
        ]);
        try {
            $frozenDt = $mockBinder->createMockForService(\DateTimeInterface::class, [], $dummyTestCase);
            assert($frozenDt->format('Y-m-d') === '2024-01-15');
            assert($_ENV['AUTOTEST_CLOCK_ISO'] === '2024-01-15T12:00:00+00:00');
            assert(SeamController::$fsFiles['/etc/app.conf'] === 'ok');
        } finally {
            SeamController::restore();
        }
        assert(!isset($_ENV['AUTOTEST_CLOCK_ISO']));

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
                return new class implements \Tests\Autotest\EventBusInterface {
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
            assert(file_exists('autotest-fs://app.conf'));
            assert(file_get_contents('autotest-fs://app.conf') === 'port=8080');
            assert(file_get_contents('autotest-http://api/status') === '{"ok":true}');
        } finally {
            SeamController::restore();
        }
        assert(!in_array('autotest-fs', stream_get_wrappers(), true));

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
    } catch (\Throwable $e) {
        $errors[] = "AutotestHydrator end-to-end failed: " . $e->getMessage();
        echo "  AutotestHydrator end-to-end FAILED: " . get_class($e) . ": " . $e->getMessage() . "\n";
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
