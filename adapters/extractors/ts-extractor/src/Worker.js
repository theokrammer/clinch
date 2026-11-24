const crypto = require('crypto');

class Worker {
  constructor() {
    this.ts = null;
    try {
      this.ts = require('typescript');
    } catch (_) {
      // Fallback parser if typescript module is not installed globally/locally
    }
  }

  handleRequest(request) {
    const id = request.id !== undefined ? request.id : null;
    const method = request.method || '';
    const params = request.params || {};

    if (method === 'ping') {
      return {
        jsonrpc: '2.0',
        id,
        result: { status: 'pong', version: '1.0.0', runtime: 'node-' + process.version }
      };
    }

    if (method === 'extract_file') {
      const filePath = params.file_path || '';
      const source = params.source_content || '';

      try {
        const result = this.analyzeSource(filePath, source);
        return {
          jsonrpc: '2.0',
          id,
          result
        };
      } catch (err) {
        return {
          jsonrpc: '2.0',
          id,
          error: {
            code: -32603,
            message: 'Extraction error: ' + (err.message || String(err))
          }
        };
      }
    }

    return {
      jsonrpc: '2.0',
      id,
      error: {
        code: -32601,
        message: 'Method not found: ' + method
      }
    };
  }

  analyzeSource(filePath, source) {
    const implHash = 'sha256:' + crypto.createHash('sha256').update(source).digest('hex');

    // Extract signatures and public contracts
    const dependencies = {};
    const targets = [];
    const diagnostics = [];

    // Simple robust AST/token extraction
    const lines = source.split('\n');
    const lineOffsets = [];
    let offsetAcc = 0;
    for (const rawLine of lines) {
      lineOffsets.push(offsetAcc);
      offsetAcc += rawLine.length + 1;
    }

    let currentClass = null;
    let constructorArgs = [];

    for (let i = 0; i < lines.length; i++) {
      const line = lines[i].trim();

      // Class match
      const classMatch = line.match(/(?:export\s+)?class\s+(\w+)/);
      if (classMatch) {
        currentClass = classMatch[1];
      }

      // Constructor parameter properties match
      const ctorMatch = line.match(/constructor\s*\(([^)]*)\)/);
      if (ctorMatch && currentClass) {
        const rawParams = ctorMatch[1].split(',');
        constructorArgs = [];
        for (const raw of rawParams) {
          const trimmed = raw.trim();
          if (!trimmed) continue;
          const clean = trimmed.replace(/@\w+(?:\([^)]*\))?\s*/g, '').replace(/^(?:(?:public|private|protected|readonly)\s+)+/, '');
          const parts = clean.split(':');
          const pName = parts[0].trim().replace(/\?$/, '');
          const pType = parts[1] ? parts[1].split('=')[0].trim() : 'any';

          constructorArgs.push({
            name: pName,
            param_type: pType,
            constraints: pType === 'number' ? ['finite'] : (pType === 'string' ? ['non-empty'] : []),
            default_value: null
          });

          if (!['string', 'number', 'boolean', 'any', 'unknown'].includes(pType)) {
            dependencies[pType] = 'contract_sha256:discovered';
          }
        }
      }

      // Standalone function match (when outside class)
      const fnMatch = !currentClass && (
        line.match(/(?:export\s+(?:default\s+)?)?(?:async\s+)?function(?:\s+(\w+))?\s*\(([^)]*)\)\s*(?::\s*([^\{]+))?\s*\{/)
        || line.match(/(?:export\s+)?(?:const|let|var)\s+(\w+)\s*=\s*(?:async\s+)?(?:\(([^)]*)\)|(\w+))\s*(?::\s*([^=>\{]+))?\s*=>/)
      );
      if (fnMatch) {
        const fnName = fnMatch[1] || 'default';
        if (!['if', 'for', 'while', 'switch', 'catch'].includes(fnName)) {
          const rawParams = (fnMatch[2] !== undefined ? fnMatch[2] : (fnMatch[4] || '')).split(',');
          const params = [];
          for (const raw of rawParams) {
            const trimmed = raw.trim();
            if (!trimmed) continue;
            const clean = trimmed.replace(/@\w+(?:\([^)]*\))?\s*/g, '').replace(/^(?:(?:public|private|protected|readonly)\s+)+/, '');
            const parts = clean.split(':');
            const pName = parts[0].trim().replace(/\?$/, '');
            const pType = parts[1] ? parts[1].split('=')[0].trim() : 'any';
            params.push({
              name: pName,
              param_type: pType,
              constraints: pType === 'number' ? ['finite'] : (pType === 'string' ? ['non-empty'] : []),
              default_value: null
            });
          }
          const returnType = fnMatch[3] ? fnMatch[3].trim() : (fnMatch[5] ? fnMatch[5].trim() : null);
          const fnBody = this._extractBracedBody(source, lineOffsets[i]);
          const meta = this._extractBodyMetadata(fnBody, params, []);
          targets.push({
            id: fnName,
            kind: 'function',
            signature: {
              constructor_args: [],
              parameters: params,
              return_type: returnType
            },
            detected_side_effects: meta.sideEffects,
            relational_constraints: meta.relational_constraints,
            sequential_mock_targets: meta.sequential_mock_targets,
            has_catch_block: meta.has_catch_block,
            emitted_events: meta.emitted_events,
            reads_props: [],
            writes_props: [],
            mock_call_hints: [],
            scenarios: []
          });
        }
      }

      // Method match
      const methodMatch = line.match(/(?:public\s+|static\s+|async\s+)*(\w+)\s*\(([^)]*)\)\s*(?::\s*([^\{]+))?\s*\{/);
      if (methodMatch && currentClass) {
        const methodName = methodMatch[1];
        if (!['if', 'for', 'while', 'switch', 'catch', 'constructor'].includes(methodName) && !methodName.startsWith('_')) {
          const isStatic = line.includes('static ');
          const rawParams = methodMatch[2].split(',');
          const params = [];
          for (const raw of rawParams) {
            const trimmed = raw.trim();
            if (!trimmed) continue;
            const clean = trimmed.replace(/@\w+(?:\([^)]*\))?\s*/g, '').replace(/^(?:(?:public|private|protected|readonly)\s+)+/, '');
            const parts = clean.split(':');
            const pName = parts[0].trim().replace(/\?$/, '');
            const pType = parts[1] ? parts[1].split('=')[0].trim() : 'any';
            params.push({
              name: pName,
              param_type: pType,
              constraints: pType === 'number' ? ['finite'] : (pType === 'string' ? ['non-empty'] : []),
              default_value: null
            });
          }

          const returnType = methodMatch[3] ? methodMatch[3].trim() : null;
          const methodBody = this._extractBracedBody(source, lineOffsets[i]);
          const meta = this._extractBodyMetadata(methodBody, params, constructorArgs);

          targets.push({
            id: `${currentClass}.${methodName}`,
            kind: isStatic ? 'function' : 'method',
            signature: {
              constructor_args: constructorArgs,
              parameters: params,
              return_type: returnType
            },
            detected_side_effects: meta.sideEffects,
            relational_constraints: meta.relational_constraints,
            sequential_mock_targets: meta.sequential_mock_targets,
            has_catch_block: meta.has_catch_block,
            emitted_events: meta.emitted_events,
            reads_props: meta.reads_props,
            writes_props: meta.writes_props,
            mock_call_hints: meta.mock_call_hints,
            scenarios: []
          });
        }
      }
    }

    const contractSignature = targets.map(t => `${t.id}(${t.signature.parameters.map(p => p.name + ':' + p.param_type).join(',')})`).join(';');
    const publicContractHash = 'contract_sha256:' + crypto.createHash('sha256').update(contractSignature).digest('hex');

    return {
      file: filePath,
      impl_hash: implHash,
      public_contract_hash: publicContractHash,
      dependencies,
      targets,
      diagnostics
    };
  }

  _extractBracedBody(source, fromIndex) {
    const openIdx = source.indexOf('{', fromIndex);
    if (openIdx === -1) return '';
    let depth = 0;
    for (let i = openIdx; i < source.length; i++) {
      const ch = source[i];
      if (ch === '{') depth++;
      else if (ch === '}') {
        depth--;
        if (depth === 0) {
          return source.slice(openIdx + 1, i);
        }
      }
    }
    return source.slice(openIdx + 1);
  }

  _extractBodyMetadata(body, params, constructorArgs) {
    const sideEffects = [];
    if (body.includes('process.exit') || body.includes('process.abort')) {
      sideEffects.push({
        effect_type: 'unmockable_side_effect',
        target: 'process.exit',
        mockable: false,
      });
    }
    if (body.includes('Math.random(') || body.includes('randomUUID(') || body.includes('randomBytes(') || body.includes('getRandomValues(')) {
      sideEffects.push({ effect_type: 'rng', target: 'random', mockable: true });
    }
    if (body.includes('Date.now(') || body.includes('new Date(')) {
      sideEffects.push({ effect_type: 'clock_read', target: 'clock.now', mockable: true });
    }
    if (body.includes('fetch(')) {
      sideEffects.push({ effect_type: 'http_call', target: 'fetch', mockable: true });
    }
    const fsLitMatch = body.match(/(?:fs\.readFileSync|readFileSync|fs\.promises\.readFile|fs\.readFile|fs\.existsSync)\s*\(\s*['"]([^'"]+)['"]/);
    if (fsLitMatch) {
      sideEffects.push({ effect_type: 'fs_read', target: `fs.read:${fsLitMatch[1]}`, mockable: true });
    } else if (body.includes('fs.readFileSync(') || body.includes('readFileSync(') || body.includes('fs.promises.readFile(')) {
      sideEffects.push({ effect_type: 'fs_read', target: 'fs.read', mockable: true });
    }
    const svcCallRe = /this\.(\w+)\.([a-zA-Z0-9_]+)\(/g;
    const svcCounts = new Map();
    const mock_call_hints = [];
    const ctorDepNames = new Set((constructorArgs || []).map(c => c.name));
    let m;
    while ((m = svcCallRe.exec(body)) !== null) {
      const tgt = `${m[1]}.${m[2]}`;
      sideEffects.push({ effect_type: 'service_call', target: tgt, mockable: true });
      svcCounts.set(tgt, (svcCounts.get(tgt) || 0) + 1);
      if (ctorDepNames.has(m[1])) {
        const openIdx = m.index + m[0].length - 1;
        const argsSlice = this._extractBalancedParen(body, openIdx);
        let literal_args = [];
        let mutate_arg_index = null;
        let mutate_prop = null;
        if (argsSlice !== null && argsSlice.trim() !== '') {
          const rawArgs = argsSlice.split(',');
          let allLit = true;
          rawArgs.forEach((rawArg, idx) => {
            const a = rawArg.trim();
            if (/^['"].*['"]$/.test(a)) {
              literal_args.push(a.slice(1, -1));
            } else if (/^-?\d+$/.test(a)) {
              literal_args.push(parseInt(a, 10));
            } else if (a === 'true' || a === 'false') {
              literal_args.push(a === 'true');
            } else {
              allLit = false;
              if (/^[A-Za-z_][A-Za-z0-9_]*$/.test(a)) {
                const before = body.slice(0, m.index);
                const after = body.slice(openIdx + argsSlice.length + 2);
                if (new RegExp(`\\b(?:const|let|var)\\s+${a}\\s*(?::[^=]+)?=\\s*\\{`).test(before)) {
                  const pHit = after.match(new RegExp(`\\b${a}\\.([A-Za-z_][A-Za-z0-9_]*)`));
                  if (pHit) {
                    mutate_arg_index = idx;
                    mutate_prop = pHit[1];
                  }
                }
              }
            }
          });
          if (!allLit) literal_args = [];
        }
        const unconditional = this._braceDepthAt(body, m.index) === 0;
        const hint = { target: tgt, literal_args, unconditional };
        if (mutate_arg_index !== null && mutate_prop !== null) {
          hint.mutate_arg_index = mutate_arg_index;
          hint.mutate_prop = mutate_prop;
        }
        mock_call_hints.push(hint);
      }
    }

    const hasLoop = body.includes('for (') || body.includes('for(') || body.includes('while (')
      || body.includes('.forEach(') || body.includes('.map(');
    const sequential_mock_targets = [];
    for (const [tgt, count] of svcCounts.entries()) {
      if (count >= 2 || hasLoop) {
        sequential_mock_targets.push(tgt);
        if (sequential_mock_targets.length >= 2) break;
      }
    }

    const has_catch_block = body.includes('catch (') || body.includes('catch(') || body.includes('catch {');

    const emitted_events = [];
    const evRe = /(?:\.(?:emit|dispatch)\(\s*['"]([A-Za-z0-9_.:-]+)['"]|dispatchEvent\(\s*new\s+(?:Custom)?Event\(\s*['"]([A-Za-z0-9_.:-]+)['"])/g;
    while ((m = evRe.exec(body)) !== null) {
      const ev = m[1] || m[2];
      if (ev && !emitted_events.includes(ev)) {
        emitted_events.push(ev);
        if (emitted_events.length >= 4) break;
      }
    }

    const paramNames = new Set((params || []).map(p => p.name));
    const relational_constraints = [];
    const relRe = /\b([A-Za-z_][A-Za-z0-9_]*)\s*(===|!==|<=|>=|==|!=|<|>)\s*([A-Za-z_][A-Za-z0-9_]*)\b/g;
    while ((m = relRe.exec(body)) !== null) {
      const lhs = m[1];
      const rhs = m[3];
      if (lhs !== rhs && paramNames.has(lhs) && paramNames.has(rhs)) {
        const op = m[2] === '===' ? '==' : (m[2] === '!==' ? '!=' : m[2]);
        const c = `rel:${lhs}${op}${rhs}`;
        if (!relational_constraints.includes(c)) {
          relational_constraints.push(c);
          if (relational_constraints.length >= 4) break;
        }
      }
    }
    const arithRe = /\b(?:(\d+)\s*\*\s*)?([A-Za-z_][A-Za-z0-9_]*)\s*([+-])\s*([A-Za-z_][A-Za-z0-9_]*)\s*(===|!==|<=|>=|==|!=|<|>)\s*(-?\d+|[A-Za-z_][A-Za-z0-9_]*)\b/g;
    while ((m = arithRe.exec(body)) !== null) {
      const p1 = m[2];
      const p2 = m[4];
      const rhs = m[6];
      if (!paramNames.has(p1) || !paramNames.has(p2)) continue;
      if (!/^-?\d+$/.test(rhs) && !paramNames.has(rhs)) continue;
      const op = m[5] === '===' ? '==' : (m[5] === '!==' ? '!=' : m[5]);
      const k = m[1] ? `${m[1]}*` : '';
      const c = `arith:${k}${p1} ${m[3]} ${p2} ${op} ${rhs}`;
      if (!relational_constraints.includes(c)) {
        relational_constraints.push(c);
      }
    }
    const ifRe = /\bif\s*\(/g;
    while ((m = ifRe.exec(body)) !== null) {
      const cond = this._extractBalancedParen(body, m.index + m[0].length - 1);
      if (!cond || (!cond.includes('&&') && !cond.includes('||'))) continue;
      const norm = this._normalizeCompound(cond, paramNames);
      if (norm && !relational_constraints.includes(`compound:${norm}`)) {
        relational_constraints.push(`compound:${norm}`);
      }
    }

    const excludedDeps = new Set();
    for (const cp of constructorArgs || []) {
      const t = (cp.param_type || '').toLowerCase();
      if (t && !['string', 'number', 'boolean', 'any', 'unknown'].includes(t)
        && !t.endsWith('[]') && !t.startsWith('array<') && !t.startsWith('map<') && !t.startsWith('set<')) {
        excludedDeps.add(cp.name);
      }
    }

    const writes_props = [];
    const writeRe = /this\.([A-Za-z_][A-Za-z0-9_]*)\s*(?:\[[^\]]*\]\s*)?(?:=[^=>]|\+=|-=|\+\+|--)/g;
    while ((m = writeRe.exec(body)) !== null) {
      const prop = m[1];
      if (!excludedDeps.has(prop) && !writes_props.includes(prop)) {
        writes_props.push(prop);
        if (writes_props.length >= 8) break;
      }
    }
    const mutCallRe = /this\.([A-Za-z_][A-Za-z0-9_]*)\.(?:push|pop|shift|unshift|splice|set|add|delete|clear)\s*\(/g;
    while ((m = mutCallRe.exec(body)) !== null) {
      const prop = m[1];
      if (!excludedDeps.has(prop) && !writes_props.includes(prop)) {
        writes_props.push(prop);
        if (writes_props.length >= 8) break;
      }
    }

    const reads_props = [];
    const readRe = /this\.([A-Za-z_][A-Za-z0-9_]*)/g;
    while ((m = readRe.exec(body)) !== null) {
      const prop = m[1];
      if (excludedDeps.has(prop)) continue;
      const rest = body.slice(m.index + m[0].length);
      if (/^\s*\(/.test(rest)) continue;
      if (/^\s*(?:\[[^\]]*\]\s*)?(?:=[^=>]|\+=|-=|\+\+|--)/.test(rest)) continue;
      if (!reads_props.includes(prop)) {
        reads_props.push(prop);
        if (reads_props.length >= 8) break;
      }
    }

    return {
      sideEffects,
      relational_constraints,
      sequential_mock_targets,
      has_catch_block,
      emitted_events,
      reads_props,
      writes_props,
      mock_call_hints,
    };
  }

  _extractBalancedParen(s, openIdx) {
    let depth = 0;
    for (let i = openIdx; i < s.length; i++) {
      if (s[i] === '(') depth++;
      else if (s[i] === ')') {
        depth--;
        if (depth === 0) return s.slice(openIdx + 1, i);
      }
    }
    return null;
  }

  _braceDepthAt(s, offset) {
    let depth = 0;
    let inSq = false;
    let inDq = false;
    for (let i = 0; i < offset && i < s.length; i++) {
      const ch = s[i];
      if (ch === "'" && !inDq) inSq = !inSq;
      else if (ch === '"' && !inSq) inDq = !inDq;
      else if (!inSq && !inDq) {
        if (ch === '{') depth++;
        else if (ch === '}') depth = Math.max(0, depth - 1);
      }
    }
    return depth;
  }

  _normalizeCompound(cond, paramNames) {
    const parts = cond.split(/(\&\&|\|\||\(|\))/);
    let norm = '';
    let clauses = 0;
    for (const rawTok of parts) {
      const t = rawTok.trim();
      if (!t) continue;
      if (t === '&&' || t === '||' || t === '(' || t === ')') {
        norm += t;
        continue;
      }
      const m = t.match(/^(!?[A-Za-z_][A-Za-z0-9_]*)(?:\s*(===|!==|<=|>=|==|!=|<|>)\s*(-?\d+(?:\.\d+)?|['"][^'"]+['"]|true|false))?$/);
      if (!m) return null;
      const ident = m[1].replace(/^!/, '');
      if (!paramNames.has(ident)) return null;
      clauses++;
      if (clauses > 4) return null;
      if (m[2]) {
        const op = m[2] === '===' ? '==' : (m[2] === '!==' ? '!=' : m[2]);
        norm += `${ident} ${op} ${m[3]}`;
      } else {
        norm += m[1];
      }
    }
    return clauses >= 2 ? norm : null;
  }
}

module.exports = { Worker };
