<?php
declare(strict_types=1);

namespace Autotest\Hydrator;

final class MockBinder
{
    private static ?self $activeInstance = null;
    private DtoHydrator $dtoHydrator;
    private array $capturedEvents = [];
    /** @var array<string, int> */
    private array $mockCallTrace = [];

    public function __construct(DtoHydrator $dtoHydrator)
    {
        $this->dtoHydrator = $dtoHydrator;
    }

    public static function getActiveInstance(): ?self
    {
        return self::$activeInstance;
    }

    public function resetCapturedEvents(): void
    {
        $this->capturedEvents = [];
    }

    public function getCapturedEvents(): array
    {
        return $this->capturedEvents;
    }

    public function resetMockCallTrace(): void
    {
        $this->mockCallTrace = [];
    }

    public function recordMockCall(string $key): void
    {
        if ($key === '') {
            return;
        }
        $this->mockCallTrace[$key] = ($this->mockCallTrace[$key] ?? 0) + 1;
    }

    /**
     * @return array<string, int>
     */
    public function getMockCallTrace(): array
    {
        $trace = $this->mockCallTrace;
        ksort($trace);
        return $trace;
    }

    private function maybeRecordEvent(string $methodName, array $args): void
    {
        if (in_array($methodName, ['dispatch', 'emit', 'trigger'], true) && !empty($args)) {
            $first = $args[0];
            $evName = is_string($first)
                ? $first
                : (is_object($first) ? (new \ReflectionClass($first))->getShortName() : (string)$first);
            $entry = ['name' => $evName];
            if (count($args) > 1) {
                $payload = [];
                foreach (array_slice($args, 1) as $extra) {
                    if (is_scalar($extra) || $extra === null || is_array($extra)) {
                        $payload[] = $extra;
                    }
                }
                if (!empty($payload)) {
                    $entry['payload'] = $payload;
                }
            }
            $this->capturedEvents[] = $entry;
        }
    }

    public function createMockForService(string $interfaceOrClass, array $mockSpecs, object $testCase, int $depth = 0): object
    {
        if ($depth > 3) {
            return new \stdClass();
        }
        $cleanName = ltrim($interfaceOrClass, '\\');
        if ($cleanName === 'BackedEnum' || $cleanName === 'UnitEnum') {
            return $this->synthesizeDefaultForType($cleanName, $depth, $testCase);
        }

        $special = $this->specialTypeInstance($cleanName);
        if ($special !== null) {
            return $special;
        }
        if (class_exists($cleanName) && empty($mockSpecs) && $this->isUnextendable($cleanName)) {
            $d = $this->synthesizeDefaultForType($cleanName, $depth + 1, $testCase);
            if (is_object($d)) {
                return $d;
            }
        }

        if (is_callable([$testCase, 'createMock'])) {
            try {
                $mock = $testCase->createMock($interfaceOrClass);
            } catch (\Throwable) {
                $d = $this->synthesizeDefaultForType($cleanName, $depth + 1, $testCase);
                return is_object($d) ? $d : new \stdClass();
            }
        } else {
            // Standalone reflection fallback
            if (!interface_exists($interfaceOrClass) && !class_exists($interfaceOrClass)) {
                return $this->createDynamicMockInterface($interfaceOrClass, $mockSpecs, $depth);
            }
            $ref = new \ReflectionClass($interfaceOrClass);
            if ($ref->isInterface() || !$this->isUnextendable($interfaceOrClass)) {
                return $this->createDynamicMockInterface($interfaceOrClass, $mockSpecs, $depth);
            }
            return $this->synthesizeDefaultForType($interfaceOrClass, $depth + 1, $testCase) ?? $ref->newInstanceWithoutConstructor();
        }

        $configuredMethods = [];
        $specsByMethod = [];
        foreach ($mockSpecs as $spec) {
            $target = $spec['target'] ?? '';
            $parts = str_contains($target, '::') ? explode('::', $target) : explode('.', $target);
            $methodName = end($parts);
            $specsByMethod[$methodName][] = $spec;
        }

        foreach ($specsByMethod as $methodName => $methodSpecs) {
            $configuredMethods[$methodName] = true;
            $singleSpec = count($methodSpecs) === 1;
            $firstExpectCalls = $singleSpec ? ($methodSpecs[0]['expect_calls'] ?? null) : null;
            $callIndices = array_fill(0, count($methodSpecs), 0);

            $invocation = $mock->expects($firstExpectCalls !== null ? $testCase->exactly($firstExpectCalls) : $testCase->any())
                ->method($methodName);

            $invocation->willReturnCallback(function (...$actualArgs) use ($interfaceOrClass, $methodName, $methodSpecs, $singleSpec, &$callIndices) {
                $this->recordMockCall($interfaceOrClass . '::' . $methodName);
                $this->maybeRecordEvent($methodName, $actualArgs);

                $chosenIdx = null;
                if ($singleSpec) {
                    $chosenIdx = 0;
                    $whenArgs = $methodSpecs[0]['when_args'] ?? [];
                    foreach ($whenArgs as $idx => $matcherSpec) {
                        if (isset($actualArgs[$idx])) {
                            $this->assertArgumentMatches($matcherSpec, $actualArgs[$idx]);
                        }
                    }
                } else {
                    foreach ($methodSpecs as $sIdx => $spec) {
                        $whenArgs = $spec['when_args'] ?? [];
                        if (!empty($whenArgs) && $this->matchesAllArguments($whenArgs, $actualArgs)) {
                            $chosenIdx = $sIdx;
                            break;
                        }
                    }
                    if ($chosenIdx === null) {
                        foreach ($methodSpecs as $sIdx => $spec) {
                            if (empty($spec['when_args'])) {
                                $chosenIdx = $sIdx;
                                break;
                            }
                        }
                    }
                }

                if ($chosenIdx === null) {
                    return null;
                }
                $spec = $methodSpecs[$chosenIdx];
                $returns = $spec['returns'] ?? [];
                $mutateArgs = $spec['mutate_args'] ?? [];

                foreach ($mutateArgs as $argIdx => $mutation) {
                    $idx = (int)$argIdx;
                    if (isset($actualArgs[$idx]) && is_object($actualArgs[$idx]) && is_array($mutation)) {
                        foreach ($mutation as $k => $v) {
                            if (property_exists($actualArgs[$idx], $k)) {
                                $actualArgs[$idx]->$k = $this->dtoHydrator->hydrate($v);
                            }
                        }
                    }
                }

                if (empty($returns)) {
                    return null;
                }

                $cIdx = $callIndices[$chosenIdx];
                $retSpec = $returns[$cIdx] ?? end($returns);
                $callIndices[$chosenIdx] = $cIdx + 1;

                if (isset($retSpec['exception'])) {
                    $excClass = $retSpec['exception']['type'] ?? 'Exception';
                    $excMsg = $retSpec['exception']['message'] ?? '';
                    throw new $excClass($excMsg);
                }

                $retVal = $retSpec['return'] ?? ($retSpec['value'] ?? null);
                return $this->dtoHydrator->hydrate($retVal);
            });
        }

        // Configure type-aware defaults for unconfigured PHPUnit mock methods (self/static & final classes)
        if ((interface_exists($interfaceOrClass) || class_exists($interfaceOrClass)) && $depth < 3) {
            $ref = new \ReflectionClass($interfaceOrClass);
            foreach ($ref->getMethods(\ReflectionMethod::IS_PUBLIC) as $m) {
                $mName = $m->getName();
                if ($m->isConstructor() || $m->isDestructor() || $m->isStatic() || isset($configuredMethods[$mName])) {
                    continue;
                }
                if (in_array($mName, ['dispatch', 'emit', 'trigger'], true)) {
                    try {
                        $rt = $m->getReturnType();
                        $mock->method($mName)->willReturnCallback(
                            function (...$actualArgs) use ($mName, $rt, $mock, $interfaceOrClass, $depth, $testCase) {
                                $this->recordMockCall($interfaceOrClass . '::' . $mName);
                                $this->maybeRecordEvent($mName, $actualArgs);
                                if ($rt instanceof \ReflectionNamedType) {
                                    $rtName = $rt->getName();
                                    if ($rtName === 'void' || $rtName === 'never') {
                                        return;
                                    }
                                    if ($rtName === 'self' || $rtName === 'static' || ltrim($rtName, '\\') === ltrim($interfaceOrClass, '\\')) {
                                        return $mock;
                                    }
                                    if ($rtName === 'object' && !empty($actualArgs) && is_object($actualArgs[0])) {
                                        return $actualArgs[0];
                                    }
                                    if (!$rt->allowsNull()) {
                                        if ($rt->isBuiltin()) {
                                            return match ($rtName) {
                                                'array', 'iterable' => [],
                                                'string' => '',
                                                'int' => 0,
                                                'float' => 0.0,
                                                'bool', 'false' => false,
                                                'true' => true,
                                                'object' => new \stdClass(),
                                                default => null,
                                            };
                                        }
                                        if (class_exists($rtName) || interface_exists($rtName) || enum_exists($rtName)) {
                                            return $this->synthesizeDefaultForType($rtName, $depth + 1, $testCase);
                                        }
                                    }
                                }
                                return null;
                            }
                        );
                    } catch (\Throwable) {
                    }
                    continue;
                }
                if ($mName === 'generate') {
                    try {
                        $mock->method($mName)->willReturnCallback(
                            static fn(...$a) => str_repeat('0', isset($a[0]) && is_int($a[0]) && $a[0] > 0 ? $a[0] : 16)
                        );
                    } catch (\Throwable) {
                    }
                    continue;
                }
                $rt = $m->getReturnType();
                if (!($rt instanceof \ReflectionNamedType) || $rt->allowsNull() || $rt->isBuiltin()) {
                    continue;
                }
                $rtName = $rt->getName();
                try {
                    if ($rtName === 'self' || $rtName === 'static' || ltrim($rtName, '\\') === ltrim($interfaceOrClass, '\\')) {
                        $mock->method($mName)->willReturnSelf();
                    } elseif (class_exists($rtName) || interface_exists($rtName)) {
                        $stub = $this->synthesizeDefaultForType($rtName, $depth + 1, $testCase);
                        if ($stub !== null) {
                            $mock->method($mName)->willReturn($stub);
                        }
                    }
                } catch (\Throwable) {
                    // Ignore non-configurable methods on PHPUnit mocks
                }
            }
        }

        return $mock;
    }

    public function synthesizeDefaultForType(string $typeName, int $depth = 0, ?object $testCase = null): mixed
    {
        if ($depth > 3) {
            return null;
        }

        $clean = ltrim($typeName, '?\\');
        if ($clean === '' || $clean === 'object') {
            return new \stdClass();
        }
        $specialInst = $this->specialTypeInstance($clean);
        if ($specialInst !== null && $clean !== 'BackedEnum' && $clean !== 'UnitEnum') {
            return $specialInst;
        }
        if ($clean === 'BackedEnum' || $clean === 'UnitEnum') {
            if (!enum_exists('Autotest\\Hydrator\\AutotestStubBackedEnum', false)) {
                eval('namespace Autotest\\Hydrator; enum AutotestStubBackedEnum: string { case TEST = "test"; }');
            }
            return \Autotest\Hydrator\AutotestStubBackedEnum::TEST;
        }

        if (interface_exists($clean)) {
            if ($testCase !== null && is_callable([$testCase, 'createMock'])) {
                return $this->createMockForService($clean, [], $testCase, $depth + 1);
            }
            return $this->createDynamicMockInterface($clean, [], $depth + 1);
        }

        if (!class_exists($clean)) {
            return null;
        }

        $ref = new \ReflectionClass($clean);
        if ($ref->isAbstract()) {
            return null;
        }

        // 1. Prefer named static factories when available (e.g. MatchingResult::fromFailure)
        foreach (['fromFailure', 'fromSuccess', 'create', 'get', 'fail', 'success'] as $factoryName) {
            if ($ref->hasMethod($factoryName)) {
                $fm = $ref->getMethod($factoryName);
                if ($fm->isPublic() && $fm->isStatic()) {
                    $fArgs = [];
                    foreach ($fm->getParameters() as $fp) {
                        $fArgs[] = $this->defaultArgForReflectionParam($fp, $depth + 1, $testCase);
                    }
                    try {
                        return $fm->invokeArgs(null, $fArgs);
                    } catch (\Throwable) {
                    }
                }
            }
        }

        // 2. Public constructor
        $ctor = $ref->getConstructor();
        if ($ctor === null) {
            return $ref->newInstance();
        }

        $cArgs = [];
        foreach ($ctor->getParameters() as $cp) {
            $cArgs[] = $this->defaultArgForReflectionParam($cp, $depth + 1, $testCase);
        }

        if ($ctor->isPublic()) {
            try {
                return $ref->newInstanceArgs($cArgs);
            } catch (\Throwable) {
                // Retry with numeric/zero args for classes like Ramsey\Uuid\Type\Integer('0')
                $altArgs = [];
                foreach ($ctor->getParameters() as $cp) {
                    $t = $cp->getType();
                    $tn = $t instanceof \ReflectionNamedType ? $t->getName() : '';
                    $altArgs[] = match ($tn) {
                        'string' => '0',
                        'int' => 0,
                        'float' => 0.0,
                        default => $this->defaultArgForReflectionParam($cp, $depth + 1, $testCase),
                    };
                }
                try {
                    return $ref->newInstanceArgs($altArgs);
                } catch (\Throwable) {
                }
            }
        }

        if (!$this->isUnextendable($clean)) {
            return $this->createDynamicMockInterface($clean, [], $depth + 1);
        }

        if ($ref->isInternal() && $ref->isFinal()) {
            return null;
        }

        $inst = $ref->newInstanceWithoutConstructor();
        try {
            $ctor->invokeArgs($inst, $cArgs);
        } catch (\Throwable) {
            // Ensure typed properties are initialized so getters don't throw Error: Typed property ... must not be accessed before initialization
            $cur = $ref;
            while ($cur !== false) {
                foreach ($cur->getProperties() as $prop) {
                    if ($prop->isStatic() || $prop->isInitialized($inst)) {
                        continue;
                    }
                    $pt = $prop->getType();
                    $val = null;
                    if ($pt instanceof \ReflectionNamedType && !$pt->allowsNull()) {
                        $val = match ($pt->getName()) {
                            'string' => '0',
                            'int' => 0,
                            'float' => 0.0,
                            'bool', 'false' => false,
                            'true' => true,
                            'array', 'iterable' => [],
                            'object' => new \stdClass(),
                            default => $this->synthesizeDefaultForType($pt->getName(), $depth + 1, $testCase),
                        };
                    }
                    try {
                        $prop->setValue($inst, $val);
                    } catch (\Throwable) {
                    }
                }
                $cur = $cur->getParentClass();
            }
        }
        return $inst;
    }

    /**
     * Types PHP forbids user classes from implementing/extending (enums, DateTimeInterface, Throwable, DateInterval)
     * are replaced by real instances instead of dynamic mocks.
     */
    private function specialTypeInstance(string $name): ?object
    {
        $clean = ltrim($name, '\\');
        if ($clean === '' || $clean === 'BackedEnum' || $clean === 'UnitEnum') {
            return null;
        }
        if (enum_exists($clean)) {
            $cases = $clean::cases();
            return $cases[0] ?? null;
        }
        if (strcasecmp($clean, 'DateTimeInterface') === 0 || strcasecmp($clean, 'DateTimeImmutable') === 0) {
            return new \DateTimeImmutable(SeamController::$clockIso ?? '2024-01-01T00:00:00+00:00');
        }
        if (strcasecmp($clean, 'DateTime') === 0) {
            return new \DateTime(SeamController::$clockIso ?? '2024-01-01T00:00:00+00:00');
        }
        if (strcasecmp($clean, 'DateInterval') === 0) {
            return new \DateInterval('P0D');
        }
        if (strcasecmp($clean, 'DateTimeZone') === 0) {
            return new \DateTimeZone('UTC');
        }
        if (strcasecmp($clean, 'Throwable') === 0) {
            return new \RuntimeException('autotest');
        }
        if (strcasecmp($clean, 'Traversable') === 0) {
            return new \ArrayIterator([]);
        }
        if ((strcasecmp($clean, 'Uri\\WhatWg\\Url') === 0 || strcasecmp($clean, 'Uri\\Rfc3986\\Uri') === 0) && class_exists($clean)) {
            try {
                return $clean::parse('https://example.com');
            } catch (\Throwable) {
            }
        }
        return null;
    }

    /** Final / readonly classes and classes with final constructors cannot be subclassed by mocks. */
    private function isUnextendable(string $class): bool
    {
        if (!class_exists($class)) {
            return false;
        }
        $r = new \ReflectionClass($class);
        $ctor = $r->getConstructor();
        return $r->isFinal() || $r->isReadOnly() || ($ctor !== null && $ctor->isFinal());
    }

    private function defaultArgForReflectionParam(\ReflectionParameter $param, int $depth, ?object $testCase): mixed
    {
        if ($param->isDefaultValueAvailable()) {
            return $param->getDefaultValue();
        }
        if ($param->allowsNull()) {
            return null;
        }
        $type = $param->getType();
        if ($type instanceof \ReflectionNamedType) {
            $name = $type->getName();
            return match ($name) {
                'string' => '/test',
                'int' => 1,
                'float' => 1.0,
                'bool', 'false' => false,
                'true' => true,
                'array', 'iterable' => ['GET'],
                'object' => new \stdClass(),
                default => $this->synthesizeDefaultForType($name, $depth + 1, $testCase),
            };
        }
        return null;
    }

    public function assertArgumentMatches(mixed $matcher, mixed $actual): void
    {
        if (!is_array($matcher) || !isset($matcher['$matcher'])) {
            if ($matcher !== $actual) {
                throw new \AssertionError(sprintf("Argument mismatch: expected %s, got %s", json_encode($matcher), json_encode($actual)));
            }
            return;
        }

        $kind = $matcher['$matcher'];
        switch ($kind) {
            case 'any':
                break;
            case 'exact':
                $expected = $matcher['value'] ?? null;
                if ($expected !== $actual) {
                    throw new \AssertionError(sprintf("Argument mismatch: expected %s, got %s", json_encode($expected), json_encode($actual)));
                }
                break;
            case 'regex':
                $pattern = $matcher['pattern'] ?? '//';
                if ($pattern !== '' && !in_array($pattern[0], ['/', '#', '~', '%', '@'], true)) {
                    $pattern = '/' . str_replace('/', '\/', $pattern) . '/';
                }
                if (!preg_match($pattern, (string)$actual)) {
                    throw new \AssertionError("Regex mismatch: {$actual} does not match {$pattern}");
                }
                break;
            case 'range':
                $min = $matcher['min'] ?? -INF;
                $max = $matcher['max'] ?? INF;
                if ($actual < $min || $actual > $max) {
                    throw new \AssertionError("Range mismatch: {$actual} not in [{$min}, {$max}]");
                }
                break;
            case 'subset':
                $expectedSubset = $matcher['subset'] ?? [];
                if (!is_array($actual)) {
                    throw new \AssertionError("Subset mismatch: actual is not an array");
                }
                foreach ($expectedSubset as $k => $v) {
                    if (!array_key_exists($k, $actual) || $actual[$k] !== $v) {
                        throw new \AssertionError("Subset mismatch on key {$k}");
                    }
                }
                break;
        }
    }

    private function matchesAllArguments(array $whenArgs, array $actualArgs): bool
    {
        foreach ($whenArgs as $idx => $matcherSpec) {
            if (!array_key_exists($idx, $actualArgs)) {
                return false;
            }
            try {
                $this->assertArgumentMatches($matcherSpec, $actualArgs[$idx]);
            } catch (\AssertionError) {
                return false;
            }
        }
        return true;
    }

    public function dispatchDynamicCall(array $specs, string $name, array $args, int $callIndex = 0, string $targetType = ''): mixed
    {
        $tracePrefix = $targetType !== '' ? $targetType : 'mock';
        $this->recordMockCall($tracePrefix . '::' . $name);
        $this->maybeRecordEvent($name, $args);
        $matchingSpecs = [];
        foreach ($specs as $spec) {
            $target = $spec['target'] ?? '';
            $parts = str_contains($target, '::') ? explode('::', $target) : explode('.', $target);
            if (end($parts) === $name) {
                $matchingSpecs[] = $spec;
            }
        }
        $orderedSpecs = array_merge(
            array_filter($matchingSpecs, static fn($s) => !empty($s['when_args'])),
            array_filter($matchingSpecs, static fn($s) => empty($s['when_args']))
        );
        foreach ($orderedSpecs as $spec) {
            $whenArgs = $spec['when_args'] ?? [];
            $mutateArgs = $spec['mutate_args'] ?? [];
            $returns = $spec['returns'] ?? [];

            if (!$this->matchesAllArguments($whenArgs, $args)) {
                continue;
            }

            foreach ($mutateArgs as $argIdx => $mutation) {
                $idx = (int)$argIdx;
                if (isset($args[$idx]) && is_object($args[$idx]) && is_array($mutation)) {
                    foreach ($mutation as $k => $v) {
                        if (property_exists($args[$idx], $k)) {
                            $args[$idx]->$k = $this->dtoHydrator->hydrate($v);
                        }
                    }
                }
            }

            if (empty($returns)) {
                return null;
            }

            $retSpec = $returns[$callIndex] ?? end($returns);
            if (isset($retSpec['exception'])) {
                $excClass = $retSpec['exception']['type'] ?? 'Exception';
                $excMsg = $retSpec['exception']['message'] ?? '';
                throw new $excClass($excMsg);
            }

            $retVal = $retSpec['return'] ?? ($retSpec['value'] ?? null);
            return $this->dtoHydrator->hydrate($retVal);
        }
        return null;
    }

    private function createDynamicMockInterface(string $interfaceOrClass, array $mockSpecs, int $depth = 0): object
    {
        if (!interface_exists($interfaceOrClass) && !class_exists($interfaceOrClass)) {
            return new class($mockSpecs, $this, $interfaceOrClass) {
                private array $specs;
                private MockBinder $binder;
                private string $targetType;
                private array $callCounts = [];
                public function __construct(array $specs, MockBinder $binder, string $targetType) {
                    $this->specs = $specs;
                    $this->binder = $binder;
                    $this->targetType = $targetType;
                }
                public function __call(string $name, array $args): mixed {
                    $idx = $this->callCounts[$name] ?? 0;
                    $this->callCounts[$name] = $idx + 1;
                    return $this->binder->dispatchDynamicCall($this->specs, $name, $args, $idx, $this->targetType);
                }
            };
        }

        $special = $this->specialTypeInstance($interfaceOrClass);
        if ($special !== null) {
            return $special;
        }
        if (class_exists($interfaceOrClass) && $this->isUnextendable($interfaceOrClass)) {
            $d = $this->synthesizeDefaultForType($interfaceOrClass, $depth + 1, null);
            if (is_object($d)) {
                return $d;
            }
        }

        $clean = str_replace('\\', '_', trim($interfaceOrClass, '\\'));
        $className = 'AutotestMock_' . $clean . '_' . substr(md5($interfaceOrClass), 0, 8);

        if (!class_exists($className, false)) {
            $ref = new \ReflectionClass($interfaceOrClass);
            $methodsCode = [];
            $hasCall = false;
            foreach ($ref->getMethods(\ReflectionMethod::IS_PUBLIC | \ReflectionMethod::IS_PROTECTED) as $m) {
                if ($m->isConstructor() || $m->isDestructor() || $m->isFinal()) {
                    continue;
                }
                // Only emit protected or static methods if they are abstract (e.g. AbstractSessionHandler::doRead or RandomLib\Mixer::getStrength)
                if (($m->isProtected() || $m->isStatic()) && !$m->isAbstract()) {
                    continue;
                }
                $mName = $m->getName();
                $lowerName = strtolower($mName);
                if ($lowerName === '__dispatch') {
                    continue;
                }
                $paramList = $this->formatMethodParams($m, $m->getDeclaringClass()->getName());
                $retType = '';
                $isVoid = false;
                if ($m->hasReturnType()) {
                    $rt = $m->getReturnType();
                    $rtStr = $this->formatReflectionType($rt, $interfaceOrClass);
                    if ($rtStr === 'void' || $rtStr === 'never') {
                        $isVoid = true;
                    }
                    if ($rtStr !== '') {
                        $retType = ': ' . $rtStr;
                    }
                }
                $vis = $m->isProtected() ? 'protected' : 'public';
                if ($lowerName === '__call' && !$m->isStatic()) {
                    $hasCall = true;
                    if ($isVoid) {
                        $methodsCode[] = "{$vis} function {$mName}({$paramList}){$retType} { \$a = func_get_args(); \$this->__dispatch((string)(\$a[0] ?? '__call'), is_array(\$a[1] ?? null) ? \$a[1] : []); return; }";
                    } else {
                        $methodsCode[] = "{$vis} function {$mName}({$paramList}){$retType} { \$a = func_get_args(); return \$this->__dispatch((string)(\$a[0] ?? '__call'), is_array(\$a[1] ?? null) ? \$a[1] : []); }";
                    }
                } elseif ($m->isStatic()) {
                    if ($isVoid) {
                        $methodsCode[] = "{$vis} static function {$mName}({$paramList}){$retType} { return; }";
                    } else {
                        $staticFallback = $this->staticDefaultReturnExpr($m->getReturnType(), $interfaceOrClass);
                        $methodsCode[] = "{$vis} static function {$mName}({$paramList}){$retType} { return {$staticFallback}; }";
                    }
                } elseif ($isVoid) {
                    $methodsCode[] = "{$vis} function {$mName}({$paramList}){$retType} { \$this->__dispatch('{$mName}', func_get_args()); return; }";
                } elseif ($mName === 'generate') {
                    $methodsCode[] = "{$vis} function {$mName}({$paramList}){$retType} { \$a = func_get_args(); \$r = \$this->__dispatch('{$mName}', \$a); return \$r !== null ? \$r : str_repeat('0', isset(\$a[0]) && is_int(\$a[0]) && \$a[0] > 0 ? \$a[0] : 16); }";
                } else {
                    $fallbackExpr = $this->defaultReturnExpr($m->getReturnType(), $interfaceOrClass, $depth);
                    $methodsCode[] = "{$vis} function {$mName}({$paramList}){$retType} { \$r = \$this->__dispatch('{$mName}', func_get_args()); return \$r !== null ? \$r : {$fallbackExpr}; }";
                }
            }
            $defaultCallMethod = $hasCall
                ? ''
                : "public function __call(string \$name, array \$args): mixed {\n                    return \$this->__dispatch(\$name, \$args);\n                }";
            $methodsStr = implode("\n", $methodsCode);
            $implementsOrExtends = $ref->isInterface() ? "implements \\{$interfaceOrClass}" : "extends \\{$interfaceOrClass}";
            $escapedTargetType = addslashes($interfaceOrClass);
            $code = "class {$className} {$implementsOrExtends} {
                private array \$__specs;
                private \\Autotest\\Hydrator\\MockBinder \$__binder;
                private int \$__depth;
                private array \$__callCounts = [];
                public function __construct(array \$specs, \\Autotest\\Hydrator\\MockBinder \$binder, int \$depth = 0) {
                    \$this->__specs = \$specs;
                    \$this->__binder = \$binder;
                    \$this->__depth = \$depth;
                }
                public function __dispatch(string \$name, array \$args): mixed {
                    \$idx = \$this->__callCounts[\$name] ?? 0;
                    \$this->__callCounts[\$name] = \$idx + 1;
                    return \$this->__binder->dispatchDynamicCall(\$this->__specs, \$name, \$args, \$idx, '{$escapedTargetType}');
                }
                {$defaultCallMethod}
                {$methodsStr}
            }";
            eval($code);
        }

        return new $className($mockSpecs, $this, $depth);
    }

    public function createConcreteAbstractInstance(string $abstractClass, array $constructorArgs = []): object
    {
        if (!class_exists($abstractClass)) {
            throw new \RuntimeException("Target class not found: {$abstractClass}");
        }

        self::$activeInstance = $this;
        $ref = new \ReflectionClass($abstractClass);
        if (!$ref->isAbstract()) {
            return $this->instantiateConcreteClass($ref, $constructorArgs);
        }

        $trimmed = trim($abstractClass, '\\');
        $clean = str_replace('\\', '_', $trimmed);
        $className = 'AutotestConcrete_' . $clean . '_' . substr(md5($abstractClass), 0, 8);

        if (!class_exists($className, false)) {
            $methodsCode = [];
            foreach ($ref->getMethods(\ReflectionMethod::IS_PUBLIC | \ReflectionMethod::IS_PROTECTED) as $m) {
                if (!$m->isAbstract()) {
                    continue;
                }
                $mName = $m->getName();
                $declaringOwner = $m->getDeclaringClass()->getName();
                $paramList = $this->formatMethodParams($m, $declaringOwner);
                $retType = '';
                $isVoid = false;
                $isNever = false;
                if ($m->hasReturnType()) {
                    $rt = $m->getReturnType();
                    $rtStr = $this->formatReflectionType($rt, $declaringOwner);
                    if ($rtStr === 'void') {
                        $isVoid = true;
                    } elseif ($rtStr === 'never') {
                        $isNever = true;
                    }
                    if ($rtStr !== '') {
                        $retType = ': ' . $rtStr;
                    }
                }
                $vis = $m->isProtected() ? 'protected' : 'public';
                if ($m->isConstructor()) {
                    $methodsCode[] = "{$vis} function {$mName}({$paramList}) {}";
                } elseif ($isNever) {
                    $staticKw = $m->isStatic() ? 'static ' : '';
                    $methodsCode[] = "{$vis} {$staticKw}function {$mName}({$paramList}){$retType} { throw new \\RuntimeException('Abstract method {$mName} has never return type'); }";
                } elseif ($isVoid) {
                    $staticKw = $m->isStatic() ? 'static ' : '';
                    $methodsCode[] = "{$vis} {$staticKw}function {$mName}({$paramList}){$retType} { return; }";
                } elseif ($m->isStatic()) {
                    $fallbackExpr = $this->concreteDefaultReturnExpr($m->getReturnType(), $declaringOwner, true);
                    $methodsCode[] = "{$vis} static function {$mName}({$paramList}){$retType} { return {$fallbackExpr}; }";
                } else {
                    $fallbackExpr = $this->concreteDefaultReturnExpr($m->getReturnType(), $declaringOwner, false);
                    $methodsCode[] = "{$vis} function {$mName}({$paramList}){$retType} { return {$fallbackExpr}; }";
                }
            }

            $readonlyPrefix = $ref->isReadOnly() ? 'readonly ' : '';
            $methodsStr = implode("\n", $methodsCode);
            $code = "{$readonlyPrefix}class {$className} extends \\{$trimmed} {\n{$methodsStr}\n}";
            eval($code);
        }

        return $this->instantiateConcreteClass(new \ReflectionClass($className), $constructorArgs);
    }

    private function instantiateConcreteClass(\ReflectionClass $refClass, array $constructorArgs): object
    {
        $ctor = $refClass->getConstructor();
        if ($ctor === null || $ctor->isAbstract()) {
            return $refClass->newInstance();
        }

        $resolvedArgs = [];
        $refPool = [];
        $idx = 0;
        foreach ($ctor->getParameters() as $param) {
            if ($param->isVariadic()) {
                if (array_key_exists($idx, $constructorArgs)) {
                    $val = $constructorArgs[$idx];
                    if ($param->isPassedByReference()) {
                        $refPool[$idx] = $val;
                        $resolvedArgs[] = &$refPool[$idx];
                    } else {
                        $resolvedArgs[] = $val;
                    }
                }
                break;
            }
            if (array_key_exists($idx, $constructorArgs)) {
                $val = $constructorArgs[$idx];
            } else {
                $val = $this->defaultArgForReflectionParam($param, 0, null);
            }
            if ($param->isPassedByReference()) {
                $refPool[$idx] = $val;
                $resolvedArgs[] = &$refPool[$idx];
            } else {
                $resolvedArgs[] = $val;
            }
            $idx++;
        }

        if ($ctor->isPublic()) {
            return $refClass->newInstanceArgs($resolvedArgs);
        }

        $instance = $refClass->newInstanceWithoutConstructor();
        $ctor->invokeArgs($instance, $resolvedArgs);
        return $instance;
    }

    private function formatMethodParams(\ReflectionMethod $m, string $ownerClass): string
    {
        $params = [];
        foreach ($m->getParameters() as $p) {
            $pStr = '';
            if ($p->hasType()) {
                $typeStr = $this->formatReflectionType($p->getType(), $ownerClass);
                if ($typeStr !== '') {
                    $pStr .= $typeStr . ' ';
                }
            }
            if ($p->isPassedByReference()) {
                $pStr .= '&';
            }
            if ($p->isVariadic()) {
                $pStr .= '...';
            }
            $pStr .= '$' . $p->getName();
            if (!$p->isVariadic()) {
                $defaultExpr = $this->formatParamDefaultValue($p);
                if ($defaultExpr !== null) {
                    $pStr .= ' = ' . $defaultExpr;
                }
            }
            $params[] = $pStr;
        }
        return implode(', ', $params);
    }

    private function formatParamDefaultValue(\ReflectionParameter $p): ?string
    {
        try {
            if ($p->isDefaultValueAvailable()) {
                $def = $p->getDefaultValue();
                if (is_object($def) && !($def instanceof \UnitEnum)) {
                    if ($p->allowsNull()) {
                        return 'null';
                    }
                    $cls = get_class($def);
                    $rc = new \ReflectionClass($cls);
                    $ctor = $rc->getConstructor();
                    if ($ctor === null || $ctor->getNumberOfRequiredParameters() === 0) {
                        return 'new \\' . ltrim($cls, '\\') . '()';
                    }
                    return null;
                }
                return var_export($def, true);
            }
        } catch (\Throwable) {
        }

        if ($p->isOptional()) {
            if ($p->allowsNull()) {
                return 'null';
            }
            $type = $p->getType();
            if ($type instanceof \ReflectionNamedType) {
                return match ($type->getName()) {
                    'string' => "''",
                    'int' => '0',
                    'float' => '0.0',
                    'bool', 'false' => 'false',
                    'true' => 'true',
                    'array', 'iterable' => '[]',
                    default => null,
                };
            }
        }
        return null;
    }

    private function concreteDefaultReturnExpr(?\ReflectionType $type, string $ownerClass, bool $isStatic): string
    {
        if ($type === null) {
            return 'null';
        }
        if ($type instanceof \ReflectionUnionType) {
            if ($type->allowsNull()) {
                return 'null';
            }
            foreach ($type->getTypes() as $sub) {
                $expr = $this->concreteDefaultReturnExpr($sub, $ownerClass, $isStatic);
                if ($expr !== 'null') {
                    return $expr;
                }
            }
            return 'null';
        }
        if ($type instanceof \ReflectionNamedType && !$type->allowsNull()) {
            $name = $type->getName();
            if (!$isStatic && ($name === 'self' || $name === 'static' || ($ownerClass !== '' && ltrim($name, '\\') === ltrim($ownerClass, '\\')))) {
                return '$this';
            }
            if ($type->isBuiltin()) {
                return match ($name) {
                    'array', 'iterable' => '[]',
                    'string' => "''",
                    'int' => '0',
                    'float' => '0.0',
                    'bool', 'false' => 'false',
                    'true' => 'true',
                    'object' => 'new \stdClass()',
                    'callable' => 'static fn() => null',
                    default => 'null',
                };
            }
            if (enum_exists($name)) {
                return '\\' . ltrim($name, '\\') . '::cases()[0]';
            }
            if (class_exists($name) || interface_exists($name)) {
                $escaped = var_export($name, true);
                return "\\Autotest\\Hydrator\\MockBinder::getActiveInstance()?->synthesizeDefaultForType({$escaped}, 1)";
            }
        }
        return 'null';
    }

    private function formatReflectionType(?\ReflectionType $type, string $ownerClass): string
    {
        if ($type === null) {
            return '';
        }

        if ($type instanceof \ReflectionNamedType) {
            $name = $type->getName();
            if ($name === 'self') {
                $name = '\\' . ltrim($ownerClass, '\\');
            } elseif ($name === 'static' || $type->isBuiltin()) {
                // keep as-is (int, string, mixed, void, never, null, true, false, static, etc.)
            } else {
                $name = '\\' . ltrim($name, '\\');
            }

            if ($type->allowsNull() && !in_array($name, ['mixed', 'null', 'void', 'never'], true)) {
                return '?' . $name;
            }
            return $name;
        }

        if ($type instanceof \ReflectionUnionType) {
            $parts = array_map(function ($t) use ($ownerClass) {
                $formatted = $this->formatReflectionType($t, $ownerClass);
                if ($t instanceof \ReflectionIntersectionType && $formatted !== '') {
                    return '(' . $formatted . ')';
                }
                return $formatted;
            }, $type->getTypes());
            return implode('|', array_filter($parts, fn($p) => $p !== ''));
        }

        if ($type instanceof \ReflectionIntersectionType) {
            $parts = array_map(fn($t) => $this->formatReflectionType($t, $ownerClass), $type->getTypes());
            return implode('&', array_filter($parts, fn($p) => $p !== ''));
        }

        return '';
    }

    private function defaultReturnExpr(?\ReflectionType $type, string $ownerClass = '', int $depth = 0): string
    {
        if ($type instanceof \ReflectionNamedType && !$type->allowsNull()) {
            $name = $type->getName();
            if ($name === 'self' || $name === 'static' || ($ownerClass !== '' && ltrim($name, '\\') === ltrim($ownerClass, '\\'))) {
                return '$this';
            }
            if ($type->isBuiltin()) {
                return match ($name) {
                    'array', 'iterable' => '[]',
                    'string' => "''",
                    'int' => '0',
                    'float' => '0.0',
                    'bool', 'false' => 'false',
                    'true' => 'true',
                    'object' => 'new \stdClass()',
                    default => 'null',
                };
            }
            if ($depth < 3 && (class_exists($name) || interface_exists($name) || enum_exists($name))) {
                $escaped = var_export($name, true);
                return "\$this->__binder->synthesizeDefaultForType({$escaped}, \$this->__depth + 1)";
            }
        }
        return 'null';
    }

    private function staticDefaultReturnExpr(?\ReflectionType $type, string $ownerClass = ''): string
    {
        if ($type instanceof \ReflectionNamedType && !$type->allowsNull()) {
            $name = $type->getName();
            if ($type->isBuiltin()) {
                return match ($name) {
                    'array', 'iterable' => '[]',
                    'string' => "''",
                    'int' => '0',
                    'float' => '0.0',
                    'bool', 'false' => 'false',
                    'true' => 'true',
                    'object' => 'new \stdClass()',
                    default => 'null',
                };
            }
            if (enum_exists($name)) {
                return '\\' . ltrim($name, '\\') . '::cases()[0]';
            }
        }
        return 'null';
    }
}
