export function applyDiscount(price, tier, predicate) {
  if (price <= 0) {
    throw new RangeError('price must be positive');
  }
  if (typeof predicate === 'function' && !predicate(price)) {
    return price;
  }
  if (tier === 'vip') {
    return Math.round(price * 0.8);
  }
  if (tier === 'member') {
    return Math.round(price * 0.9);
  }
  return price;
}

export function makeMultiplier(factor) {
  return (value) => value * factor;
}
