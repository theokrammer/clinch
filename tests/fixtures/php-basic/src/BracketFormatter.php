<?php
declare(strict_types=1);

namespace Fixtures\PhpBasic;

final class BracketFormatter extends AbstractFormatter
{
    public function delimiter(): string
    {
        return '[]';
    }

    protected function prefix(): string
    {
        return '[';
    }

    protected function suffix(): string
    {
        return ']';
    }
}
