<?php
declare(strict_types=1);

namespace Fixtures\PhpBasic;

final class Money
{
    private function __construct(
        private readonly int $cents,
        private readonly string $currency = 'USD',
    ) {}

    public static function of(int $cents, string $currency = 'USD'): self
    {
        if ($cents < 0) {
            throw new \InvalidArgumentException('Negative amount');
        }
        return new self($cents, $currency);
    }

    public function cents(): int
    {
        return $this->cents;
    }

    public function currency(): string
    {
        return $this->currency;
    }

    public function add(self $other): self
    {
        if ($this->currency !== $other->currency) {
            throw new \InvalidArgumentException('Currency mismatch');
        }
        return new self($this->cents + $other->cents, $this->currency);
    }
}
