<?php
declare(strict_types=1);

namespace Fixtures\PhpBasic;

abstract class AbstractFormatter
{
    public function wrap(string $text): string
    {
        return $this->prefix() . $text . $this->suffix();
    }

    abstract protected function prefix(): string;
    abstract protected function suffix(): string;
}
