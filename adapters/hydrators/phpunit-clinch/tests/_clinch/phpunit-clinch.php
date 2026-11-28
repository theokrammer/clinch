<?php
declare(strict_types=1);

/**
 * clinch/phpunit - Self-contained single-file offline vendor fallback
 * Dual-licensed under MIT OR Apache-2.0
 */

namespace Clinch\Hydrator;

if (!class_exists('Clinch\Hydrator\ClinchHydrator')) {
    require_once __DIR__ . '/../../src/Loader.php';
    require_once __DIR__ . '/../../src/DtoHydrator.php';
    require_once __DIR__ . '/../../src/MockBinder.php';
    require_once __DIR__ . '/../../src/TargetInvoker.php';
    require_once __DIR__ . '/../../src/OutcomeAsserter.php';
    require_once __DIR__ . '/../../src/RecorderHook.php';
    require_once __DIR__ . '/../../src/ClinchHydrator.php';
}
