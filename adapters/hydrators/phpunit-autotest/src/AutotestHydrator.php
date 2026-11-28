<?php
declare(strict_types=1);

namespace Autotest\Hydrator;

final class AutotestHydrator
{
    private Loader $loader;
    private DtoHydrator $dtoHydrator;
    private MockBinder $mockBinder;
    private TargetInvoker $targetInvoker;
    private OutcomeAsserter $outcomeAsserter;
    private RecorderHook $recorderHook;

    public function __construct()
    {
        $this->loader = new Loader();
        $this->dtoHydrator = new DtoHydrator();
        $this->mockBinder = new MockBinder($this->dtoHydrator);
        $this->targetInvoker = new TargetInvoker($this->dtoHydrator, $this->mockBinder);
        $this->outcomeAsserter = new OutcomeAsserter($this->dtoHydrator);
        $this->recorderHook = new RecorderHook();
    }

    public function executeScenario(string $scenarioFilePath, array $scenarioSpec, object $testCase, array $options = []): void
    {
        $this->dtoHydrator->setMockContext($this->mockBinder, $testCase);

        // 1. Resolve references if needed
        $mocks = $scenarioSpec['mocks'] ?? [];
        $inputs = $scenarioSpec['inputs'] ?? [];
        $expected = $scenarioSpec['expected'] ?? [];

        // 2. Identify target signature from document
        $data = $this->loader->loadScenarioFile($scenarioFilePath);
        $targetId = null;
        $nonDeterministic = false;
        $constructorArgsSpec = [];

        $requestedTargetId = $options['target_id'] ?? ($scenarioSpec['$target_id'] ?? null);
        foreach ($data['targets'] ?? [] as $target) {
            if ($requestedTargetId !== null && ($target['id'] ?? null) !== $requestedTargetId) {
                continue;
            }
            foreach ($target['scenarios'] ?? [] as $sc) {
                if ($sc['name'] === ($scenarioSpec['name'] ?? '')) {
                    $targetId = $target['id'];
                    foreach ($target['detected_side_effects'] ?? [] as $eff) {
                        $t = $eff['type'] ?? ($eff['effect_type'] ?? '');
                        if ($t === 'rng' || $t === 'clock_read') {
                            $nonDeterministic = true;
                        }
                    }
                    $constructorArgsSpec = $target['signature']['constructor_args'] ?? [];
                    if (empty($mocks) && isset($sc['mocks'])) {
                        $mocks = $sc['mocks'];
                    }
                    if (empty($inputs) && isset($sc['inputs'])) {
                        $inputs = $sc['inputs'];
                    }
                    if (empty($expected) && isset($sc['expected'])) {
                        $expected = $sc['expected'];
                    }
                    break 2;
                }
            }
        }

        if ($targetId === null) {
            throw new \RuntimeException("Unable to locate target ID for scenario: {$scenarioSpec['name']}");
        }

        $fixtures = $data['fixtures'] ?? [];
        foreach ($mocks as &$m) {
            if (isset($m['$ref'])) {
                $refKey = str_replace('#/fixtures/', '', $m['$ref']);
                if (isset($fixtures[$refKey])) {
                    $m = $fixtures[$refKey];
                }
            }
        }
        unset($m);

        // 3. Bind mocks, constructor overrides & invoke target inside a single try/catch
        // so exceptions thrown during producer-chain constructor_overrides or $factory setup are recorded and asserted.
        $targetClass = '';
        $targetNamespace = '';
        if (str_contains($targetId, '::')) {
            [$targetClass] = explode('::', $targetId, 2);
            $lastSlash = strrpos($targetClass, '\\');
            if ($lastSlash !== false) {
                $targetNamespace = substr($targetClass, 0, $lastSlash);
            }
        }
        $this->dtoHydrator->setTargetNamespace($targetNamespace);

        $constructorOverrides = $scenarioSpec['constructor_overrides'] ?? [];
        $setupCalls = $scenarioSpec['setup_calls'] ?? [];
        $postCalls = $scenarioSpec['post_calls'] ?? [];
        $invokeReturnedArgs = array_key_exists('invoke_returned_args', $scenarioSpec)
            ? $scenarioSpec['invoke_returned_args']
            : null;
        $factorySpec = $scenarioSpec['factory'] ?? null;
        $concreteClass = is_string($scenarioSpec['concrete_class'] ?? null) ? $scenarioSpec['concrete_class'] : null;
        if (is_array($factorySpec) && !empty($factorySpec['method']) && preg_match('/random|uuid/i', (string)$factorySpec['method'])) {
            $nonDeterministic = true;
        }
        if (!empty($postCalls)) {
            $postJson = (string)json_encode($postCalls);
            if (preg_match('/random|uuid/i', $postJson) || str_contains($targetClass, 'Random')) {
                $nonDeterministic = true;
            }
        }
        if (!empty($constructorOverrides)) {
            $overrideJson = (string)json_encode($constructorOverrides);
            if (str_contains($overrideJson, 'Random') || str_contains($overrideJson, 'TimeGenerator') || str_contains($overrideJson, 'TimeProvider') || str_contains($targetClass, 'Random')) {
                $nonDeterministic = true;
            }
        }

        // Fallback: load case-mismatched PSR-4 source files (e.g. FeedProxy.php declaring class Feedproxy)
        if ($targetClass !== '' && !class_exists($targetClass) && !empty($data['source']['file'])) {
            $relSrc = ltrim((string)$data['source']['file'], '/');
            $candidates = [
                getcwd() . '/' . $relSrc,
                dirname($scenarioFilePath, 2) . '/' . $relSrc,
                dirname($scenarioFilePath, 3) . '/' . $relSrc,
                dirname($scenarioFilePath, 4) . '/' . $relSrc,
            ];
            foreach ($candidates as $cand) {
                if (is_file($cand)) {
                    require_once $cand;
                    break;
                }
            }
        }

        // Prefer live PHP reflection types for constructor params so FQCNs match
        $refCtorParams = [];
        $ctorClass = $targetClass;
        if ($concreteClass !== null && $concreteClass !== '') {
            $resolvedConcrete = $this->dtoHydrator->resolveTypeName($concreteClass);
            if ($resolvedConcrete !== '' && class_exists($resolvedConcrete)) {
                $targetNeedsConcrete = $targetClass === '' || !class_exists($targetClass);
                if (!$targetNeedsConcrete) {
                    $targetRef = new \ReflectionClass($targetClass);
                    $targetNeedsConcrete = $targetRef->isAbstract() || $targetRef->getConstructor() === null;
                }
                if ($targetNeedsConcrete) {
                    $ctorClass = $resolvedConcrete;
                }
            }
        }
        if ($ctorClass !== '' && class_exists($ctorClass)) {
            $refCls = new \ReflectionClass($ctorClass);
            $refCtor = $refCls->getConstructor();
            if ($refCtor !== null) {
                foreach ($refCtor->getParameters() as $rp) {
                    $rt = $rp->getType();
                    $rtName = $rt instanceof \ReflectionNamedType ? $rt->getName() : null;
                    $refCtorParams[$rp->getName()] = $rtName;
                }
            }
        }

        $actualReturn = null;
        $actualException = null;
        $seams = is_array($scenarioSpec['seams'] ?? null) ? $scenarioSpec['seams'] : [];
        $this->mockBinder->resetCapturedEvents();
        $initialObLevel = ob_get_level();
        $staticClasses = [];
        if ($targetClass !== '') {
            $staticClasses[] = $targetClass;
        }
        if ($ctorClass !== '' && $ctorClass !== $targetClass) {
            $staticClasses[] = $ctorClass;
        }
        $this->collectDtoTypes($inputs, $staticClasses);
        $this->collectDtoTypes($constructorOverrides, $staticClasses);
        $this->collectDtoTypes($postCalls, $staticClasses);
        $staticSnapshots = $this->captureStaticState(array_values(array_unique($staticClasses)));
        $prevSessionName = function_exists('session_name') ? @session_name() : false;
        $prevUseCookies = ini_get('session.use_cookies');
        $prevSaveHandler = ini_get('session.save_handler');
        $prevSavePath = ini_get('session.save_path');
        $autoloaderRegistered = false;
        $missingClassAutoloader = static function (string $missingClass) use ($targetClass, $ctorClass, $concreteClass): void {
            if (
                $missingClass === ''
                || $missingClass === $targetClass
                || $missingClass === $ctorClass
                || $missingClass === $concreteClass
                || str_starts_with($missingClass, 'Autotest\\')
                || str_starts_with($missingClass, 'PHPUnit\\')
                || str_ends_with($missingClass, 'Exception')
                || str_ends_with($missingClass, 'Error')
                || class_exists($missingClass, false)
                || interface_exists($missingClass, false)
            ) {
                return;
            }
            $clean = ltrim($missingClass, '\\');
            if (!str_contains($clean, '\\') || str_starts_with($clean, 'Autotest\\') || str_starts_with($clean, 'PHPUnit\\')) {
                return;
            }
            if (!preg_match('/^(?:[A-Za-z_][A-Za-z0-9_]*\\\\)+[A-Za-z_][A-Za-z0-9_]*$/', $clean)) {
                return;
            }
            $pos = strrpos($clean, '\\');
            $ns = substr($clean, 0, $pos);
            $short = substr($clean, $pos + 1);
            $reserved = [
                'self', 'static', 'parent', 'mixed', 'object', 'never', 'void',
                'callable', 'iterable', 'null', 'true', 'false', 'bool', 'int',
                'float', 'string', 'array', 'resource',
            ];
            if (in_array(strtolower($short), $reserved, true)) {
                return;
            }
            @eval("namespace {$ns}; class {$short} { public function __construct(...\$args) {} public function __call(string \$n, array \$a): mixed { return null; } public static function __callStatic(string \$n, array \$a): mixed { return null; } public function __get(string \$k): mixed { return null; } public function __set(string \$k, mixed \$v): void {} }");
        };
        SeamController::apply($seams);

        try {
            $mockInstances = [];
            foreach ($constructorArgsSpec as $ctorParam) {
                $paramType = $ctorParam['type'];
                $paramName = $ctorParam['name'];

                if (array_key_exists($paramName, $constructorOverrides)) {
                    $mockInstances[] = $this->dtoHydrator->hydrate($constructorOverrides[$paramName]);
                    continue;
                }

                // Resolve short class/interface/enum names relative to target class namespace or reflection
                $resolvedType = $this->dtoHydrator->resolveTypeName(ltrim($refCtorParams[$paramName] ?? $paramType, '?'));

                // Match mocks targeting this parameter
                $matchingMocks = array_filter($mocks, function ($m) use ($paramName, $resolvedType) {
                    $target = $m['target'] ?? '';
                    $shortType = basename(str_replace('\\', '/', $resolvedType));
                    return str_starts_with($target, $paramName . '.')
                        || str_starts_with($target, $paramName . '::')
                        || str_starts_with($target, $resolvedType . '::')
                        || str_starts_with($target, $resolvedType . '.')
                        || str_starts_with($target, $shortType . '::')
                        || str_starts_with($target, $shortType . '.');
                });

                if (!empty($matchingMocks) || interface_exists($resolvedType) || class_exists($resolvedType) || enum_exists($resolvedType)) {
                    $mockInstances[] = $this->mockBinder->createMockForService($resolvedType, $matchingMocks, $testCase);
                } elseif (array_key_exists('default_value', $ctorParam) && $ctorParam['default_value'] !== null) {
                    $mockInstances[] = $this->dtoHydrator->hydrate($ctorParam['default_value'], $paramType);
                } else {
                    $cleanType = ltrim($paramType, '?');
                    $nativeType = ltrim((string)($refCtorParams[$paramName] ?? ''), '?');
                    $effectiveType = $cleanType !== '' ? $cleanType : $nativeType;
                    if (str_starts_with($paramType, '?') || str_contains($paramType, 'null')) {
                        $mockInstances[] = null;
                    } elseif (
                        $nativeType === 'array'
                        || $nativeType === 'iterable'
                        || str_ends_with($effectiveType, '[]')
                        || str_starts_with($effectiveType, 'array<')
                        || str_starts_with($effectiveType, 'list<')
                    ) {
                        $mockInstances[] = ['GET'];
                    } else {
                        $scalarKey = match ($effectiveType) {
                            'string', 'int', 'float', 'bool', 'array', 'iterable' => $effectiveType,
                            default => $nativeType,
                        };
                        $mockInstances[] = match ($scalarKey) {
                            'string' => '/test',
                            'int' => 1,
                            'float' => 1.0,
                            'bool' => false,
                            'array', 'iterable' => ['GET'],
                            default => null,
                        };
                    }
                }
            }

            spl_autoload_register($missingClassAutoloader, true, false);
            $autoloaderRegistered = true;

            $actualReturn = $this->targetInvoker->invokeTarget(
                $targetId,
                $mockInstances,
                $inputs,
                $setupCalls,
                $invokeReturnedArgs,
                $factorySpec,
                $postCalls,
                $concreteClass
            );
        } catch (\Throwable $t) {
            $actualException = $t;
        } finally {
            if ($autoloaderRegistered) {
                spl_autoload_unregister($missingClassAutoloader);
            }
            SeamController::restore();
            $this->restoreStaticState($staticSnapshots);
            if (function_exists('session_status') && session_status() === \PHP_SESSION_ACTIVE) {
                @session_write_close();
            }
            if (!headers_sent()) {
                if (isset($prevSessionName) && is_string($prevSessionName) && $prevSessionName !== '') {
                    @session_name($prevSessionName);
                }
                if (isset($prevSaveHandler) && is_string($prevSaveHandler) && $prevSaveHandler !== '') {
                    @ini_set('session.save_handler', $prevSaveHandler);
                }
                if (isset($prevSavePath) && is_string($prevSavePath)) {
                    @ini_set('session.save_path', $prevSavePath);
                }
                if (function_exists('session_set_save_handler')) {
                    @session_set_save_handler(new \SessionHandler(), false);
                }
            }
            if (isset($prevUseCookies) && is_string($prevUseCookies)) {
                @ini_set('session.use_cookies', $prevUseCookies);
            }
            while (ob_get_level() < $initialObLevel) {
                ob_start();
            }
        }

        $capturedEvents = $this->mockBinder->getCapturedEvents();

        if (getenv('AUTOTEST_RECORD') !== false || !empty($options['record'])) {
            $recorded = $this->recorderHook->recordOutcome($actualReturn, $actualException, $nonDeterministic, $capturedEvents);
            if (json_encode($recorded) === false) {
                unset($recorded['value']);
            }
            if (!empty($options['record_output'])) {
                file_put_contents($options['record_output'], json_encode($recorded, JSON_PRETTY_PRINT | JSON_INVALID_UTF8_SUBSTITUTE));
            } else {
                $stagingPath = str_replace('.autotest.json', '.autotest.staging.json', $scenarioFilePath);
                if ($stagingPath === $scenarioFilePath) {
                    $stagingPath = $scenarioFilePath . '.staging.json';
                }
                $entries = [];
                if (file_exists($stagingPath)) {
                    $decoded = json_decode((string)file_get_contents($stagingPath), true);
                    if (is_array($decoded)) {
                        $entries = $decoded;
                    }
                }
                $scenarioName = $scenarioSpec['name'] ?? 'unnamed';
                $entry = [
                    'target' => $targetId,
                    'scenario' => $scenarioName,
                    'recorded_at' => gmdate('Y-m-d\TH:i:s\Z'),
                    'mode' => 'recorded_sandbox',
                    'expected' => $recorded,
                ];
                $replaced = false;
                foreach ($entries as $idx => $existing) {
                    if (($existing['target'] ?? null) === $targetId && ($existing['scenario'] ?? null) === $scenarioName) {
                        $entries[$idx] = $entry;
                        $replaced = true;
                        break;
                    }
                }
                if (!$replaced) {
                    $entries[] = $entry;
                }
                $encoded = json_encode($entries, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES | JSON_INVALID_UTF8_SUBSTITUTE);
                if (is_string($encoded)) {
                    file_put_contents($stagingPath, $encoded);
                }
            }
            return;
        }

        // 5. Outcome assertion
        $this->outcomeAsserter->assertOutcome($actualReturn, $actualException, $expected, $testCase, $capturedEvents);
    }

    /**
     * @param list<string> $classes
     */
    private function collectDtoTypes(mixed $value, array &$classes): void
    {
        if (!is_array($value)) {
            return;
        }
        if (isset($value['$type']) && is_string($value['$type']) && $value['$type'] !== '') {
            $classes[] = $this->dtoHydrator->resolveTypeName($value['$type']);
        }
        foreach ($value as $item) {
            if (is_array($item)) {
                $this->collectDtoTypes($item, $classes);
            }
        }
    }

    /**
     * @param list<string> $classes
     * @return list<array{prop: \ReflectionProperty, initialized: bool, value: mixed}>
     */
    private function captureStaticState(array $classes): array
    {
        $snapshots = [];
        $seen = [];
        foreach ($classes as $cls) {
            if ($cls === '' || !class_exists($cls)) {
                continue;
            }
            try {
                $refCls = new \ReflectionClass($cls);
            } catch (\Throwable) {
                continue;
            }
            if ($refCls->isEnum()) {
                continue;
            }
            foreach ($refCls->getProperties(\ReflectionProperty::IS_STATIC) as $prop) {
                if ($prop->isReadOnly()) {
                    continue;
                }
                $declaring = $prop->getDeclaringClass()->getName();
                $key = $declaring . '::' . $prop->getName();
                if (isset($seen[$key])) {
                    continue;
                }
                $seen[$key] = true;
                try {
                    $initialized = $prop->isInitialized();
                    if (!$initialized) {
                        continue;
                    }
                    $snapshots[] = [
                        'prop' => $prop,
                        'value' => $prop->getValue(),
                    ];
                } catch (\Throwable) {
                }
            }
        }
        return $snapshots;
    }

    /**
     * @param list<array{prop: \ReflectionProperty, value: mixed}> $snapshots
     */
    private function restoreStaticState(array $snapshots): void
    {
        foreach ($snapshots as $entry) {
            try {
                $entry['prop']->setValue(null, $entry['value']);
            } catch (\Throwable) {
            }
        }
    }
}
