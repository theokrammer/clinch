export class Counter {
  constructor(initial = 0) {
    this.value = initial;
  }

  increment(step = 1) {
    this.value += step;
    return this.value;
  }

  getValue() {
    return this.value;
  }
}
