export type Status = 'draft' | 'published' | 'archived';

export interface OrderInput {
  id: string;
  status: Status;
  total: number;
}

export interface Notifier {
  send(recipient: string, message: string): boolean;
}

export abstract class BasePolicy {
  abstract threshold(): number;

  public allows(score: number): boolean {
    return score >= this.threshold();
  }
}

export class StrictPolicy extends BasePolicy {
  public threshold(): number {
    return 80;
  }
}

export class OrderWorkflow {
  constructor(private readonly notifier: Notifier) {}

  public publish(order: OrderInput, filter?: (total: number) => boolean): boolean {
    if (order.status !== 'draft' || order.total <= 0) {
      return false;
    }
    if (filter && !filter(order.total)) {
      return false;
    }
    return this.notifier.send(order.id, 'published');
  }
}
