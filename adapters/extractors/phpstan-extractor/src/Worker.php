<?php
declare(strict_types=1);

namespace Autotest\PhpStanExtractor;

final class Worker
{
    public function handleRequest(array $request): array
    {
        $id = $request['id'] ?? null;
        $method = $request['method'] ?? '';
        $params = $request['params'] ?? [];

        if ($method === 'ping') {
            return [
                'jsonrpc' => '2.0',
                'id' => $id,
                'result' => ['status' => 'pong', 'version' => '1.0.0', 'runtime' => 'php-' . PHP_VERSION],
            ];
        }

        if ($method === 'extract_file') {
            $filePath = (string)($params['file_path'] ?? '');
            $source = (string)($params['source_content'] ?? '');

            try {
                $result = $this->analyzeSource($filePath, $source);
                return [
                    'jsonrpc' => '2.0',
                    'id' => $id,
                    'result' => $result,
                ];
            } catch (\Throwable $e) {
                return [
                    'jsonrpc' => '2.0',
                    'id' => $id,
                    'error' => [
                        'code' => -32603,
                        'message' => 'Extraction error: ' . $e->getMessage(),
                    ],
                ];
            }
        }

        return [
            'jsonrpc' => '2.0',
            'id' => $id,
            'error' => [
                'code' => -32601,
                'message' => 'Method not found: ' . $method,
            ],
        ];
    }

    public function analyzeSource(string $filePath, string $source): array
    {
        $implHash = 'sha256:' . hash('sha256', $source);
        $tokens = @token_get_all($source);

        $namespace = '';
        if (preg_match('/^\s*namespace\s+([^;{\s]+)\s*;/m', $source, $nsMatch)) {
            $namespace = trim($nsMatch[1]);
        }

        $useMap = [];
        if (preg_match_all('/^\s*use\s+([A-Za-z0-9_\\\\]+)(?:\s+as\s+([A-Za-z0-9_]+))?\s*;/m', $source, $useMatches, PREG_SET_ORDER)) {
            foreach ($useMatches as $m) {
                $fqcn = ltrim($m[1], '\\');
                $alias = !empty($m[2]) ? $m[2] : basename(str_replace('\\', '/', $fqcn));
                $useMap[$alias] = $fqcn;
            }
        }

        $dependencies = [];
        $targets = [];
        $classSpans = [];

        // Extract classes using token positions when available
        $classRe = '/(?:final\s+|readonly\s+|abstract\s+)*class\s+([A-Za-z0-9_]+)(?:\s+extends\s+([A-Za-z0-9_\\\\]+))?(?:\s+implements\s+([A-Za-z0-9_\\\\,\s]+?))?\s*\{/';
        if (preg_match_all($classRe, $source, $clsMatches, PREG_OFFSET_CAPTURE)) {
            foreach ($clsMatches[0] as $idx => $fullCap) {
                $className = $clsMatches[1][$idx][0];
                $openBracePos = $fullCap[1] + strlen($fullCap[0]) - 1;
                $classBody = $this->extractBracedSlice($source, $openBracePos);
                if ($classBody === null) {
                    continue;
                }
                $classSpans[] = [$openBracePos, $openBracePos + strlen($classBody) + 2];

                $implements = [];
                if (!empty($clsMatches[2][$idx][0])) {
                    $implements[] = $this->resolvePhpType(trim($clsMatches[2][$idx][0]), $useMap);
                }
                if (!empty($clsMatches[3][$idx][0])) {
                    foreach (explode(',', $clsMatches[3][$idx][0]) as $rawIf) {
                        $trimmedIf = trim($rawIf);
                        if ($trimmedIf !== '') {
                            $implements[] = $this->resolvePhpType($trimmedIf, $useMap);
                        }
                    }
                }

                $fullClassName = $namespace !== '' ? $namespace . '\\' . $className : $className;

                // Parse constructor
                $ctorParams = [];
                $privateCtor = false;
                if (preg_match('/(public|protected|private)?\s*function\s+__construct\s*\(/m', $classBody, $ctorMatch, PREG_OFFSET_CAPTURE)) {
                    $vis = !empty($ctorMatch[1][0]) ? $ctorMatch[1][0] : 'public';
                    $privateCtor = ($vis === 'private' || $vis === 'protected');
                    $openParenPos = $ctorMatch[0][1] + strlen($ctorMatch[0][0]) - 1;
                    $parenSlice = $this->extractBalancedParensSlice($classBody, $openParenPos);
                    if ($parenSlice !== null) {
                        [$rawCtorParams, $afterCtorClose] = $parenSlice;
                        $ctorDoc = $this->extractPrecedingDocblock(substr($classBody, 0, $ctorMatch[0][1]));
                        $ctorBodyBrace = strpos($classBody, '{', $afterCtorClose);
                        $ctorBody = $ctorBodyBrace !== false ? ($this->extractBracedSlice($classBody, $ctorBodyBrace) ?? '') : '';
                        $ctorParams = $this->parseParams($rawCtorParams, $ctorDoc, $useMap, $ctorBody);
                    }
                }

                foreach ($ctorParams as $dep) {
                    $dt = $dep['type'];
                    if (str_contains($dt, '\\') || str_ends_with($dt, 'Interface') || str_ends_with($dt, 'Repository')) {
                        $dependencies[$dt] = 'contract_sha256:discovered';
                    }
                }

                // Collect methods (static factories first + public methods)
                $staticFactories = [];
                $parsedMethods = [];
                $methodRe = '/(public|protected|private)?\s*(static\s+)?function\s+([A-Za-z0-9_]+)\s*\(/m';
                if (preg_match_all($methodRe, $classBody, $mMatches, PREG_OFFSET_CAPTURE)) {
                    foreach ($mMatches[0] as $mIdx => $mFull) {
                        $vis = !empty($mMatches[1][$mIdx][0]) ? $mMatches[1][$mIdx][0] : 'public';
                        $isStatic = !empty($mMatches[2][$mIdx][0]);
                        $methodName = $mMatches[3][$mIdx][0];
                        if ($methodName === '__construct') {
                            continue;
                        }
                        $openParenPos = $mFull[1] + strlen($mFull[0]) - 1;
                        $parenSlice = $this->extractBalancedParensSlice($classBody, $openParenPos);
                        if ($parenSlice === null) {
                            continue;
                        }
                        [$rawParams, $afterClose] = $parenSlice;
                        $tail = substr($classBody, $afterClose);
                        if (!preg_match('/^\s*(?::\s*([?A-Za-z0-9_\\\\|&]+))?\s*(\{|;)/', $tail, $rtMatch, PREG_OFFSET_CAPTURE)) {
                            continue;
                        }
                        $rawRt = !empty($rtMatch[1][0]) ? trim($rtMatch[1][0]) : null;
                        $docblock = $this->extractPrecedingDocblock(substr($classBody, 0, $mFull[1]));
                        $methodBody = '';
                        if ($rtMatch[2][0] === '{') {
                            $bracePos = $afterClose + $rtMatch[2][1];
                            $methodBody = $this->extractBracedSlice($classBody, $bracePos) ?? '';
                        }
                        $params = $this->parseParams($rawParams, $docblock, $useMap, $methodBody);

                        if ($vis === 'public' && $isStatic && $rawRt !== null && ($rawRt === 'self' || $rawRt === 'static' || $rawRt === $className)) {
                            $staticFactories[] = [
                                'name' => $methodName,
                                'parameters' => $params,
                            ];
                        }

                        if ($vis !== 'public') {
                            continue;
                        }
                        if (str_starts_with($methodName, '__') && $methodName !== '__toString' && $methodName !== '__debugInfo') {
                            continue;
                        }

                        $nativeRt = $rawRt !== null ? $this->resolvePhpType($rawRt, $useMap) : null;
                        $docRt = $this->extractDocblockReturn($docblock, $useMap);
                        $returnType = (($nativeRt === 'array' || $nativeRt === 'iterable' || $nativeRt === null) && $docRt !== null)
                            ? $docRt
                            : $nativeRt;

                        $parsedMethods[] = [
                            'name' => $methodName,
                            'params' => $params,
                            'return_type' => $returnType,
                            'body' => $methodBody,
                        ];
                    }
                }

                foreach ($parsedMethods as $pm) {
                    $meta = $this->extractBodyMetadata($pm['body'], $pm['params'], $ctorParams, $pm['name']);
                    $targets[] = [
                        'id' => $fullClassName . '::' . $pm['name'],
                        'kind' => 'method',
                        'signature' => [
                            'constructor_args' => $ctorParams,
                            'parameters' => $pm['params'],
                            'return_type' => $pm['return_type'],
                            'static_factories' => $staticFactories,
                            'implements' => $implements,
                            'private_constructor' => $privateCtor,
                        ],
                        'detected_side_effects' => $meta['side_effects'],
                        'relational_constraints' => $meta['relational_constraints'],
                        'sequential_mock_targets' => $meta['sequential_mock_targets'],
                        'has_catch_block' => $meta['has_catch_block'],
                        'emitted_events' => $meta['emitted_events'],
                        'reads_props' => $meta['reads_props'],
                        'writes_props' => $meta['writes_props'],
                        'mock_call_hints' => $meta['mock_call_hints'],
                        'scenarios' => [],
                    ];
                }
            }
        }

        // Top-level standalone functions (outside class bodies)
        if (preg_match_all('/^[ \t]*function\s+&?([A-Za-z0-9_]+)\s*\(/m', $source, $fnMatches, PREG_OFFSET_CAPTURE)) {
            foreach ($fnMatches[0] as $fIdx => $fFull) {
                $pos = $fFull[1];
                $insideClass = false;
                foreach ($classSpans as [$startSpan, $endSpan]) {
                    if ($pos >= $startSpan && $pos <= $endSpan) {
                        $insideClass = true;
                        break;
                    }
                }
                if ($insideClass) {
                    continue;
                }
                $fnName = $fnMatches[1][$fIdx][0];
                $openParenPos = $pos + strlen($fFull[0]) - 1;
                $parenSlice = $this->extractBalancedParensSlice($source, $openParenPos);
                if ($parenSlice === null) {
                    continue;
                }
                [$rawParams, $afterClose] = $parenSlice;
                $tail = substr($source, $afterClose);
                if (!preg_match('/^\s*(?::\s*([?A-Za-z0-9_\\\\|&]+))?\s*\{/', $tail, $rtMatch, PREG_OFFSET_CAPTURE)) {
                    continue;
                }
                $bracePos = $afterClose + strlen($rtMatch[0][0]) - 1;
                $fnBody = $this->extractBracedSlice($source, $bracePos) ?? '';
                $docblock = $this->extractPrecedingDocblock(substr($source, 0, $pos));
                $params = $this->parseParams($rawParams, $docblock, $useMap, $fnBody);
                $rawRt = !empty($rtMatch[1][0]) ? trim($rtMatch[1][0]) : null;
                $nativeRt = $rawRt !== null ? $this->resolvePhpType($rawRt, $useMap) : null;
                $docRt = $this->extractDocblockReturn($docblock, $useMap);
                $returnType = (($nativeRt === 'array' || $nativeRt === 'iterable' || $nativeRt === null) && $docRt !== null)
                    ? $docRt
                    : $nativeRt;
                $meta = $this->extractBodyMetadata($fnBody, $params, [], $fnName);
                $fnId = $namespace !== '' ? $namespace . '\\' . $fnName : $fnName;

                $targets[] = [
                    'id' => $fnId,
                    'kind' => 'function',
                    'signature' => [
                        'constructor_args' => [],
                        'parameters' => $params,
                        'return_type' => $returnType,
                        'static_factories' => [],
                        'implements' => [],
                        'private_constructor' => false,
                    ],
                    'detected_side_effects' => $meta['side_effects'],
                    'relational_constraints' => $meta['relational_constraints'],
                    'sequential_mock_targets' => [],
                    'has_catch_block' => $meta['has_catch_block'],
                    'emitted_events' => $meta['emitted_events'],
                    'reads_props' => [],
                    'writes_props' => [],
                    'mock_call_hints' => [],
                    'scenarios' => [],
                ];
            }
        }

        $contractParts = [];
        foreach ($targets as $t) {
            $ps = array_map(static fn($p) => $p['name'] . ':' . $p['type'], $t['signature']['parameters']);
            $contractParts[] = $t['id'] . '(' . implode(',', $ps) . ')';
        }
        $contractHash = 'contract_sha256:' . hash('sha256', implode(';', $contractParts));

        // Token count sanity usage so token_get_all result isn't dead
        $diagnostics = is_array($tokens) ? [] : ['token_get_all failed'];

        return [
            'file' => $filePath,
            'impl_hash' => $implHash,
            'public_contract_hash' => $contractHash,
            'dependencies' => empty($dependencies) ? new \stdClass() : $dependencies,
            'targets' => $targets,
            'diagnostics' => $diagnostics,
        ];
    }

    private function parseParams(string $rawParams, ?string $docblock, array $useMap, string $body): array
    {
        if (trim($rawParams) === '') {
            return [];
        }
        $docTypes = [];
        if ($docblock !== null && preg_match_all('/@(?:psalm-)?param\s+([^\s]+)\s+\$([A-Za-z0-9_]+)/', $docblock, $dm, PREG_SET_ORDER)) {
            foreach ($dm as $entry) {
                $docTypes[$entry[2]] = $this->resolvePhpType(trim($entry[1]), $useMap);
            }
        }

        $out = [];
        foreach ($this->splitTopLevelCommas($rawParams) as $part) {
            $trim = trim($part);
            if ($trim === '') {
                continue;
            }
            $eqParts = explode('=', $trim, 2);
            $left = trim($eqParts[0]);
            $defaultVal = null;
            if (count($eqParts) > 1) {
                $rawDefault = trim($eqParts[1]);
                if (preg_match('/^-?\d+$/', $rawDefault)) {
                    $defaultVal = (int)$rawDefault;
                } elseif (preg_match('/^-?\d+\.\d+$/', $rawDefault)) {
                    $defaultVal = (float)$rawDefault;
                } elseif ($rawDefault === 'true') {
                    $defaultVal = true;
                } elseif ($rawDefault === 'false') {
                    $defaultVal = false;
                } elseif ($rawDefault === '[]') {
                    $defaultVal = [];
                } elseif (preg_match('/^[\'"](.*)[\'"]$/', $rawDefault, $sm)) {
                    $defaultVal = $sm[1];
                }
            }

            $tokens = preg_split('/\s+/', $left) ?: [];
            $rawName = count($tokens) >= 1 ? end($tokens) : '$unknown';
            $rawType = count($tokens) >= 2 ? $tokens[count($tokens) - 2] : 'mixed';

            $isVariadic = str_starts_with($rawName, '...');
            $pname = ltrim(ltrim($rawName, '.&'), '$');
            $ptype = $this->resolvePhpType($rawType, $useMap);
            if (($ptype === 'array' || $ptype === 'mixed' || $ptype === 'iterable') && isset($docTypes[$pname])) {
                $ptype = $docTypes[$pname];
            }

            $constraints = [];
            if ($isVariadic) {
                $constraints[] = 'variadic';
            }
            $ptLower = strtolower($ptype);
            if (str_contains($ptLower, 'int') || str_contains($ptLower, 'float')) {
                $constraints[] = 'finite';
            } elseif ($ptLower === 'string') {
                $constraints[] = 'non-empty';
            }

            if ($body !== '' && $pname !== '') {
                $esc = preg_quote($pname, '/');
                if (preg_match("/foreach\s*\(\s*\\\${$esc}\s+as\b/", $body)) {
                    $constraints[] = 'loop_iter';
                }
                if (preg_match_all("/\\\$(?:this->)?{$esc}\b\s*(===|!==|<=|>=|==|!=|<|>)\s*(-?\d+(?:\.\d+)?)/", $body, $cm, PREG_SET_ORDER)) {
                    foreach (array_slice($cm, 0, 4) as $c) {
                        $op = $c[1] === '===' ? '==' : ($c[1] === '!==' ? '!=' : $c[1]);
                        $cmpStr = "cmp:{$op}:{$c[2]}";
                        if (!in_array($cmpStr, $constraints, true)) {
                            $constraints[] = $cmpStr;
                        }
                    }
                }
                if (preg_match_all("/\\\$(?:this->)?{$esc}\s*(?:===?|!==?)\s*['\"]([A-Za-z0-9_.\/:-]{1,32})['\"]/", $body, $em, PREG_SET_ORDER)) {
                    foreach (array_slice($em, 0, 6) as $e) {
                        $eqStr = 'eq:' . $e[1];
                        if (!in_array($eqStr, $constraints, true)) {
                            $constraints[] = $eqStr;
                        }
                    }
                }
            }

            $out[] = [
                'name' => $pname,
                'type' => $ptype,
                'constraints' => $constraints,
                'default_value' => $defaultVal,
            ];
        }
        return $out;
    }

    private function extractBodyMetadata(string $body, array $params, array $ctorParams, string $methodName): array
    {
        $sideEffects = [];
        $hints = [];

        foreach ($ctorParams as $cp) {
            $depName = $cp['name'];
            $pat = '/\$this->' . preg_quote($depName, '/') . '->([A-Za-z0-9_]+)\s*\(/';
            if (preg_match_all($pat, $body, $dm, PREG_SET_ORDER | PREG_OFFSET_CAPTURE)) {
                foreach ($dm as $m) {
                    $depMethod = $m[1][0];
                    $sideEffects[] = [
                        'type' => 'interface_call',
                        'target' => $depName . '.' . $depMethod,
                        'mockable' => true,
                    ];

                    $openParen = $m[0][1] + strlen($m[0][0]) - 1;
                    $parenSlice = $this->extractBalancedParensSlice($body, $openParen);
                    $litArgs = [];
                    $allLit = false;
                    $mutIdx = null;
                    $mutProp = null;
                    if ($parenSlice !== null) {
                        [$argsRaw, $afterClose] = $parenSlice;
                        $args = $this->splitTopLevelCommas($argsRaw);
                        $allLit = !empty($args);
                        foreach ($args as $idx => $rawArg) {
                            $a = trim($rawArg);
                            if (preg_match("/^['\"](.*)['\"]$/", $a, $sm)) {
                                $litArgs[] = $sm[1];
                            } elseif (preg_match('/^-?\d+$/', $a)) {
                                $litArgs[] = (int)$a;
                            } elseif ($a === 'true' || $a === 'false') {
                                $litArgs[] = ($a === 'true');
                            } else {
                                $allLit = false;
                                if (str_starts_with($a, '$')) {
                                    $vName = substr($a, 1);
                                    $before = substr($body, 0, $m[0][1]);
                                    if (str_contains($before, '$' . $vName . ' = []') || str_contains($before, '$' . $vName . ' = new ')) {
                                        $after = substr($body, $afterClose);
                                        if (preg_match('/\$' . preg_quote($vName, '/') . "(?:->([A-Za-z_][A-Za-z0-9_]*)|\[['\"]([A-Za-z_][A-Za-z0-9_]*)['\"]\])/", $after, $pm)) {
                                            $mutIdx = $idx;
                                            $mutProp = !empty($pm[1]) ? $pm[1] : $pm[2];
                                        }
                                    }
                                }
                            }
                        }
                    }
                    $uncond = $this->braceDepthAt($body, $m[0][1]) === 0;
                    $hint = [
                        'target' => $depName . '.' . $depMethod,
                        'literal_args' => $allLit ? $litArgs : [],
                        'unconditional' => $uncond,
                    ];
                    if ($mutIdx !== null && $mutProp !== null) {
                        $hint['mutate_arg_index'] = $mutIdx;
                        $hint['mutate_prop'] = $mutProp;
                    }
                    $hints[] = $hint;
                }
            }
        }

        if (str_contains($body, 'time()') || str_contains($body, 'new DateTimeImmutable(') || str_contains($body, 'new \DateTimeImmutable(')) {
            $sideEffects[] = ['type' => 'clock_read', 'target' => 'clock.now', 'mockable' => true];
        }
        $lname = strtolower($methodName);
        if (str_contains($body, 'random_bytes(') || str_contains($body, 'random_int(') || str_contains($body, 'mt_rand(') || str_contains($lname, 'random')) {
            $sideEffects[] = ['type' => 'rng', 'target' => 'random', 'mockable' => true];
        }
        if (str_contains($body, 'curl_exec(') || str_contains($body, 'curl_init(') || str_contains($body, '->sendRequest(')) {
            $sideEffects[] = ['type' => 'http_call', 'target' => 'http.request', 'mockable' => true];
        }
        if (preg_match('/(?:file_get_contents|fopen|readfile)\s*\(\s*[\'"]([^\'"]+)[\'"]/', $body, $fm)) {
            if (!str_starts_with($fm[1], 'http://') && !str_starts_with($fm[1], 'https://')) {
                $sideEffects[] = ['type' => 'fs_read', 'target' => 'fs.read:' . $fm[1], 'mockable' => true];
            } else {
                $sideEffects[] = ['type' => 'http_call', 'target' => 'http.request', 'mockable' => true];
            }
        } elseif (str_contains($body, 'fopen(') || str_contains($body, 'fread(') || str_contains($body, 'readfile(')) {
            $sideEffects[] = ['type' => 'fs_read', 'target' => 'fs.read', 'mockable' => true];
        }
        if (str_contains($body, '$_ENV') || str_contains($body, '$_SERVER') || str_contains($body, 'exec(') || str_contains($body, 'system(')) {
            $sideEffects[] = ['type' => 'unmockable_side_effect', 'target' => 'global.state', 'mockable' => false];
        }

        $paramNames = array_map(static fn($p) => $p['name'], $params);
        $relConstraints = [];
        if (preg_match_all('/\$([A-Za-z0-9_]+)\s*(===|!==|<=|>=|==|!=|<|>)\s*\$([A-Za-z0-9_]+)/', $body, $rm, PREG_SET_ORDER)) {
            foreach ($rm as $r) {
                if ($r[1] !== $r[3] && in_array($r[1], $paramNames, true) && in_array($r[3], $paramNames, true)) {
                    $op = $r[2] === '===' ? '==' : ($r[2] === '!==' ? '!=' : $r[2]);
                    $c = "rel:{$r[1]}{$op}{$r[3]}";
                    if (!in_array($c, $relConstraints, true)) {
                        $relConstraints[] = $c;
                    }
                }
            }
        }
        if (preg_match_all('/(?:(\d+)\s*\*\s*)?\$([A-Za-z0-9_]+)\s*([+-])\s*\$([A-Za-z0-9_]+)\s*(===|!==|<=|>=|==|!=|<|>)\s*(-?\d+|\$[A-Za-z0-9_]+)/', $body, $am, PREG_SET_ORDER)) {
            foreach ($am as $a) {
                if (!in_array($a[2], $paramNames, true) || !in_array($a[4], $paramNames, true)) {
                    continue;
                }
                $rhs = str_starts_with($a[6], '$') ? substr($a[6], 1) : $a[6];
                if (str_starts_with($a[6], '$') && !in_array($rhs, $paramNames, true)) {
                    continue;
                }
                $op = $a[5] === '===' ? '==' : ($a[5] === '!==' ? '!=' : $a[5]);
                $k = $a[1] !== '' ? $a[1] . '*' : '';
                $c = "arith:{$k}{$a[2]} {$a[3]} {$a[4]} {$op} {$rhs}";
                if (!in_array($c, $relConstraints, true)) {
                    $relConstraints[] = $c;
                }
            }
        }
        if (preg_match_all('/\bif\s*\(/', $body, $im, PREG_OFFSET_CAPTURE)) {
            foreach (array_slice($im[0], 0, 5) as $hit) {
                $paren = $this->extractBalancedParensSlice($body, $hit[1] + strlen($hit[0]) - 1);
                if ($paren === null) {
                    continue;
                }
                $cond = $paren[0];
                if (str_contains($cond, '&&') || str_contains($cond, '||')) {
                    $norm = $this->normalizeCompound($cond, $paramNames);
                    if ($norm !== null && !in_array('compound:' . $norm, $relConstraints, true)) {
                        $relConstraints[] = 'compound:' . $norm;
                    }
                }
            }
        }

        $hasLoop = str_contains($body, 'foreach') || str_contains($body, 'for (') || str_contains($body, 'while (');
        $svcCounts = [];
        foreach ($sideEffects as $se) {
            if ($se['type'] === 'interface_call') {
                $svcCounts[$se['target']] = ($svcCounts[$se['target']] ?? 0) + 1;
            }
        }
        $seqTargets = [];
        foreach ($svcCounts as $tgt => $cnt) {
            if ($cnt >= 2 || $hasLoop) {
                $seqTargets[] = $tgt;
            }
        }

        $emittedEvents = [];
        if (preg_match_all('/->dispatch\(\s*new\s+([A-Za-z0-9_\\\\]+)/', $body, $evCls)) {
            foreach ($evCls[1] as $ev) {
                $short = basename(str_replace('\\', '/', $ev));
                if (!in_array($short, $emittedEvents, true)) {
                    $emittedEvents[] = $short;
                }
            }
        }
        if (preg_match_all('/->(?:dispatch|emit|trigger)\(\s*[\'"]([A-Za-z0-9_.:-]+)[\'"]/', $body, $evStr)) {
            foreach ($evStr[1] as $ev) {
                if (!in_array($ev, $emittedEvents, true)) {
                    $emittedEvents[] = $ev;
                }
            }
        }

        $excluded = [];
        foreach ($ctorParams as $cp) {
            $clean = strtolower(ltrim($cp['type'], '?'));
            if ($clean !== '' && !in_array($clean, ['int', 'integer', 'float', 'double', 'string', 'bool', 'boolean', 'array', 'iterable', 'mixed', 'callable'], true)) {
                $excluded[$cp['name']] = true;
            }
        }
        $writes = [];
        if (preg_match_all('/\$this->([A-Za-z_][A-Za-z0-9_]*)\s*(?:\[[^\]]*\]\s*)?(?:=[^=]|\.=|\+=|-=|\+\+|--)/', $body, $wm)) {
            foreach ($wm[1] as $prop) {
                if (!isset($excluded[$prop]) && !in_array($prop, $writes, true)) {
                    $writes[] = $prop;
                }
            }
        }
        $reads = [];
        if (preg_match_all('/\$this->([A-Za-z_][A-Za-z0-9_]*)/', $body, $rmProps, PREG_OFFSET_CAPTURE)) {
            foreach ($rmProps[0] as $idx => $full) {
                $prop = $rmProps[1][$idx][0];
                if (isset($excluded[$prop])) {
                    continue;
                }
                $rest = substr($body, $full[1] + strlen($full[0]));
                if (preg_match('/^\s*\(/', $rest) || preg_match('/^\s*(?:\[[^\]]*\]\s*)?(?:=[^=]|\.=|\+=|-=|\+\+|--)/', $rest)) {
                    continue;
                }
                if (!in_array($prop, $reads, true)) {
                    $reads[] = $prop;
                }
            }
        }

        return [
            'side_effects' => $sideEffects,
            'relational_constraints' => $relConstraints,
            'sequential_mock_targets' => $seqTargets,
            'has_catch_block' => str_contains($body, 'catch (') || str_contains($body, 'catch('),
            'emitted_events' => $emittedEvents,
            'reads_props' => $reads,
            'writes_props' => $writes,
            'mock_call_hints' => $hints,
        ];
    }

    private function normalizeCompound(string $cond, array $paramNames): ?string
    {
        $parts = preg_split('/(\&\&|\|\||\(|\))/', $cond, -1, PREG_SPLIT_DELIM_CAPTURE | PREG_SPLIT_NO_EMPTY);
        if (!is_array($parts)) {
            return null;
        }
        $norm = '';
        $clauses = 0;
        foreach ($parts as $tok) {
            $t = trim($tok);
            if ($t === '') {
                continue;
            }
            if ($t === '&&' || $t === '||' || $t === '(' || $t === ')') {
                $norm .= $t;
                continue;
            }
            if (!preg_match('/^(!?)\$([A-Za-z0-9_]+)(?:\s*(===|!==|<=|>=|==|!=|<|>)\s*(-?\d+(?:\.\d+)?|[\'"][^\'"]+[\'"]|true|false))?$/', $t, $m)) {
                return null;
            }
            if (!in_array($m[2], $paramNames, true)) {
                return null;
            }
            $clauses++;
            if ($clauses > 4) {
                return null;
            }
            if (!empty($m[3])) {
                $op = $m[3] === '===' ? '==' : ($m[3] === '!==' ? '!=' : $m[3]);
                $norm .= "{$m[2]} {$op} {$m[4]}";
            } else {
                $norm .= $m[1] . $m[2];
            }
        }
        return $clauses >= 2 ? $norm : null;
    }

    private function resolvePhpType(string $raw, array $useMap): string
    {
        $builtins = ['string', 'int', 'float', 'bool', 'array', 'callable', 'mixed', 'iterable', 'object', 'null', 'void', 'self', 'static', 'never', 'true', 'false'];
        $parts = array_map(function ($part) use ($builtins, $useMap) {
            $p = trim($part);
            $nullable = str_starts_with($p, '?');
            $noQ = ltrim($p, '?');
            $isArr = str_ends_with($noQ, '[]');
            $base = ltrim($isArr ? substr($noQ, 0, -2) : $noQ, '\\');
            if (in_array(strtolower($base), $builtins, true) || str_contains($base, '<')) {
                $resolved = $base;
            } elseif (isset($useMap[$base])) {
                $resolved = $useMap[$base];
            } else {
                $resolved = $base;
            }
            return ($nullable ? '?' : '') . $resolved . ($isArr ? '[]' : '');
        }, explode('|', $raw));
        return implode('|', $parts);
    }

    private function extractBracedSlice(string $s, int $openPos): ?string
    {
        $len = strlen($s);
        $depth = 0;
        for ($i = $openPos; $i < $len; $i++) {
            if ($s[$i] === '{') {
                $depth++;
            } elseif ($s[$i] === '}') {
                $depth--;
                if ($depth === 0) {
                    return substr($s, $openPos + 1, $i - $openPos - 1);
                }
            }
        }
        return null;
    }

    private function extractBalancedParensSlice(string $s, int $openPos): ?array
    {
        $len = strlen($s);
        $depth = 0;
        for ($i = $openPos; $i < $len; $i++) {
            if ($s[$i] === '(') {
                $depth++;
            } elseif ($s[$i] === ')') {
                $depth--;
                if ($depth === 0) {
                    return [substr($s, $openPos + 1, $i - $openPos - 1), $i + 1];
                }
            }
        }
        return null;
    }

    private function splitTopLevelCommas(string $s): array
    {
        if (trim($s) === '') {
            return [];
        }
        $out = [];
        $cur = '';
        $depth = 0;
        $inSq = false;
        $inDq = false;
        $len = strlen($s);
        for ($i = 0; $i < $len; $i++) {
            $ch = $s[$i];
            if ($ch === "'" && !$inDq) {
                $inSq = !$inSq;
            } elseif ($ch === '"' && !$inSq) {
                $inDq = !$inDq;
            } elseif (!$inSq && !$inDq) {
                if ($ch === '(' || $ch === '[') {
                    $depth++;
                } elseif ($ch === ')' || $ch === ']') {
                    $depth = max(0, $depth - 1);
                } elseif ($ch === ',' && $depth === 0) {
                    $out[] = $cur;
                    $cur = '';
                    continue;
                }
            }
            $cur .= $ch;
        }
        if (trim($cur) !== '') {
            $out[] = $cur;
        }
        return $out;
    }

    private function extractPrecedingDocblock(string $before): ?string
    {
        $trim = rtrim($before);
        if (!str_ends_with($trim, '*/')) {
            return null;
        }
        $pos = strrpos($trim, '/**');
        return $pos !== false ? substr($trim, $pos) : null;
    }

    private function extractDocblockReturn(?string $doc, array $useMap): ?string
    {
        if ($doc === null) {
            return null;
        }
        if (preg_match('/@(?:psalm-)?return\s+([^\s*]+)/', $doc, $m)) {
            $rt = trim($m[1]);
            if ($rt !== '' && $rt !== 'mixed') {
                return $this->resolvePhpType($rt, $useMap);
            }
        }
        return null;
    }

    private function braceDepthAt(string $s, int $offset): int
    {
        $depth = 0;
        $inSq = false;
        $inDq = false;
        $limit = min($offset, strlen($s));
        for ($i = 0; $i < $limit; $i++) {
            $c = $s[$i];
            if ($c === '\\' && ($inSq || $inDq)) {
                $i++;
                continue;
            }
            if ($c === "'" && !$inDq) {
                $inSq = !$inSq;
            } elseif ($c === '"' && !$inSq) {
                $inDq = !$inDq;
            } elseif (!$inSq && !$inDq) {
                if ($c === '{') {
                    $depth++;
                } elseif ($c === '}') {
                    $depth = max(0, $depth - 1);
                }
            }
        }
        return $depth;
    }
}
