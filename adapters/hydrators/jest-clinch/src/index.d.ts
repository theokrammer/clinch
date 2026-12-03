export interface ClinchExecuteOptions {
  expect?: any;
  loadModule?: (modulePath: string) => Promise<any>;
  record?: boolean;
  coverage?: boolean;
}

export declare function executeClinchScenario(
  scenarioFilePath: string,
  scenarioSpec: Record<string, any>,
  options?: ClinchExecuteOptions
): Promise<void>;

export declare function flushAllRecordings(): void;

export declare function createClinchSuite(...args: any[]): any;

export declare function createSafeModuleStub(specifier?: string): any;

export declare class ClinchHydrator {
  constructor();
  executeScenario(...args: any[]): Promise<void>;
  flushRecordings(): void;
}

export declare class Loader {
  [key: string]: any;
}

export declare class DtoHydrator {
  [key: string]: any;
}

export declare class MockBinder {
  [key: string]: any;
}

export declare class TargetInvoker {
  [key: string]: any;
}

export declare class OutcomeAsserter {
  [key: string]: any;
}

export declare class RecorderHook {
  [key: string]: any;
}

export declare class SeamController {
  [key: string]: any;
}

export declare class ModuleStubber {
  static install(options?: { projectRoot?: string; registerTs?: boolean }): void;
  static getStubbedModules(): string[];
}
