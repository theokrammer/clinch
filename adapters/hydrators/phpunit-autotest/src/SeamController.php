<?php
declare(strict_types=1);

namespace Autotest\Hydrator;

final class SeamController
{
    public static ?string $clockIso = null;
    public static ?int $rngSeed = null;
    public static array $httpResponses = [];
    public static array $fsFiles = [];

    private static bool $hadEnvClock = false;
    private static mixed $prevEnvClock = null;
    private static array $savedEnv = [];
    private static bool $fsWrapperRegistered = false;
    private static bool $httpWrapperRegistered = false;

    public static function apply(array $seams): void
    {
        self::$clockIso = isset($seams['clock_iso']) && is_string($seams['clock_iso']) && $seams['clock_iso'] !== ''
            ? $seams['clock_iso']
            : null;
        self::$rngSeed = isset($seams['rng_seed']) && is_numeric($seams['rng_seed'])
            ? (int)$seams['rng_seed']
            : null;
        self::$httpResponses = isset($seams['http_responses']) && is_array($seams['http_responses'])
            ? $seams['http_responses']
            : [];
        self::$fsFiles = isset($seams['fs_files']) && is_array($seams['fs_files'])
            ? $seams['fs_files']
            : [];

        if (self::$rngSeed !== null) {
            mt_srand(self::$rngSeed);
        }

        self::$hadEnvClock = array_key_exists('AUTOTEST_CLOCK_ISO', $_ENV);
        self::$prevEnvClock = self::$hadEnvClock ? $_ENV['AUTOTEST_CLOCK_ISO'] : null;
        if (self::$clockIso !== null) {
            $_ENV['AUTOTEST_CLOCK_ISO'] = self::$clockIso;
        }

        if (isset($seams['constants']) && is_array($seams['constants'])) {
            foreach ($seams['constants'] as $constName => $constVal) {
                if (is_string($constName) && $constName !== '' && !defined($constName)) {
                    @define($constName, $constVal);
                }
            }
        }

        self::$savedEnv = [];
        if (isset($seams['env_vars']) && is_array($seams['env_vars'])) {
            foreach ($seams['env_vars'] as $envKey => $envVal) {
                if (!is_string($envKey) || $envKey === '') {
                    continue;
                }
                self::$savedEnv[$envKey] = [
                    'had_env' => array_key_exists($envKey, $_ENV),
                    'env_val' => $_ENV[$envKey] ?? null,
                    'getenv_val' => getenv($envKey),
                ];
                $strVal = is_scalar($envVal) || $envVal === null ? (string)$envVal : (string)json_encode($envVal);
                $_ENV[$envKey] = $strVal;
                @putenv("{$envKey}={$strVal}");
            }
        }

        if (!empty(self::$fsFiles)) {
            if (in_array('autotest-fs', stream_get_wrappers(), true)) {
                @stream_wrapper_unregister('autotest-fs');
            }
            if (@stream_wrapper_register('autotest-fs', AutotestFsStreamWrapper::class)) {
                self::$fsWrapperRegistered = true;
            }
        }
        if (!empty(self::$httpResponses)) {
            if (in_array('autotest-http', stream_get_wrappers(), true)) {
                @stream_wrapper_unregister('autotest-http');
            }
            if (@stream_wrapper_register('autotest-http', AutotestHttpStreamWrapper::class)) {
                self::$httpWrapperRegistered = true;
            }
        }
    }

    public static function resolveFsFile(string $path): ?string
    {
        $clean = preg_replace('#^autotest-fs://#', '', $path) ?? $path;
        if (array_key_exists($clean, self::$fsFiles)) {
            return (string)self::$fsFiles[$clean];
        }
        $trimmed = ltrim($clean, '/');
        if (array_key_exists($trimmed, self::$fsFiles)) {
            return (string)self::$fsFiles[$trimmed];
        }
        $base = basename($clean);
        if (array_key_exists($base, self::$fsFiles)) {
            return (string)self::$fsFiles[$base];
        }
        if (array_key_exists('default.txt', self::$fsFiles)) {
            return (string)self::$fsFiles['default.txt'];
        }
        return null;
    }

    public static function resolveHttpResponse(string $url): ?array
    {
        $clean = preg_replace('#^autotest-http://#', '', $url) ?? $url;
        if (isset(self::$httpResponses[$clean]) && is_array(self::$httpResponses[$clean])) {
            return self::$httpResponses[$clean];
        }
        foreach (self::$httpResponses as $k => $v) {
            if ($k !== 'default' && is_string($k) && $k !== '' && str_contains($clean, $k) && is_array($v)) {
                return $v;
            }
        }
        if (isset(self::$httpResponses['default']) && is_array(self::$httpResponses['default'])) {
            return self::$httpResponses['default'];
        }
        return null;
    }

    public static function restore(): void
    {
        $hadRngSeed = self::$rngSeed !== null;
        self::$clockIso = null;
        self::$rngSeed = null;
        self::$httpResponses = [];
        self::$fsFiles = [];

        if ($hadRngSeed) {
            mt_srand();
        }

        if (self::$hadEnvClock) {
            $_ENV['AUTOTEST_CLOCK_ISO'] = self::$prevEnvClock;
        } else {
            unset($_ENV['AUTOTEST_CLOCK_ISO']);
        }
        self::$hadEnvClock = false;
        self::$prevEnvClock = null;

        foreach (self::$savedEnv as $envKey => $prev) {
            if ($prev['had_env']) {
                $_ENV[$envKey] = $prev['env_val'];
            } else {
                unset($_ENV[$envKey]);
            }
            if ($prev['getenv_val'] !== false) {
                @putenv("{$envKey}={$prev['getenv_val']}");
            } else {
                @putenv($envKey);
            }
        }
        self::$savedEnv = [];

        if (self::$fsWrapperRegistered) {
            if (in_array('autotest-fs', stream_get_wrappers(), true)) {
                @stream_wrapper_unregister('autotest-fs');
            }
            self::$fsWrapperRegistered = false;
        }
        if (self::$httpWrapperRegistered) {
            if (in_array('autotest-http', stream_get_wrappers(), true)) {
                @stream_wrapper_unregister('autotest-http');
            }
            self::$httpWrapperRegistered = false;
        }
    }
}

final class AutotestFsStreamWrapper
{
    public mixed $context = null;
    private string $content = '';
    private int $pos = 0;

    public function stream_open(string $path, string $mode, int $options, ?string &$opened_path): bool
    {
        $resolved = SeamController::resolveFsFile($path);
        if ($resolved === null) {
            return false;
        }
        $this->content = $resolved;
        $this->pos = 0;
        $opened_path = $path;
        return true;
    }

    public function stream_read(int $count): string
    {
        $chunk = substr($this->content, $this->pos, $count);
        $this->pos += strlen($chunk);
        return $chunk;
    }

    public function stream_eof(): bool
    {
        return $this->pos >= strlen($this->content);
    }

    public function stream_stat(): array
    {
        $len = strlen($this->content);
        return ['size' => $len, 7 => $len, 'mode' => 0100644, 2 => 0100644];
    }

    public function url_stat(string $path, int $flags): array|false
    {
        $resolved = SeamController::resolveFsFile($path);
        if ($resolved === null) {
            return false;
        }
        $len = strlen($resolved);
        return ['size' => $len, 7 => $len, 'mode' => 0100644, 2 => 0100644];
    }
}

final class AutotestHttpStreamWrapper
{
    public mixed $context = null;
    private string $content = '';
    private int $pos = 0;

    public function stream_open(string $path, string $mode, int $options, ?string &$opened_path): bool
    {
        $resp = SeamController::resolveHttpResponse($path);
        if ($resp === null) {
            return false;
        }
        $body = $resp['body'] ?? $resp;
        $this->content = is_string($body) ? $body : (string)json_encode($body);
        $this->pos = 0;
        $opened_path = $path;
        return true;
    }

    public function stream_read(int $count): string
    {
        $chunk = substr($this->content, $this->pos, $count);
        $this->pos += strlen($chunk);
        return $chunk;
    }

    public function stream_eof(): bool
    {
        return $this->pos >= strlen($this->content);
    }

    public function stream_stat(): array
    {
        $len = strlen($this->content);
        return ['size' => $len, 7 => $len, 'mode' => 0100644, 2 => 0100644];
    }
}
