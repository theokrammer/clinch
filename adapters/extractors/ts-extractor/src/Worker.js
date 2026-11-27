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
    const jsdocByEndLine = this._collectJsdocParams(source);
    const lines = source.split('\n');
    const lineOffsets = [];
    let offsetAcc = 0;
    for (const rawLine of lines) {
      lineOffsets.push(offsetAcc);
      offsetAcc += rawLine.length + 1;
    }

    let currentClass = null;
    let currentClassIsAbstract = false;
    let classEndIndex = -1;
    let constructorArgs = [];

    for (let i = 0; i < lines.length; i++) {
      if (currentClass && classEndIndex !== -1 && lineOffsets[i] >= classEndIndex) {
        currentClass = null;
        currentClassIsAbstract = false;
        constructorArgs = [];
        classEndIndex = -1;
      }

      const line = lines[i].trim();

      // Class match
      const classMatch = line.match(/(?:export\s+(?:default\s+)?)?(abstract\s+)?class\s+(\w+)/);
      if (classMatch) {
        currentClass = classMatch[2];
        currentClassIsAbstract = Boolean(classMatch[1]);
        constructorArgs = [];
        classEndIndex = this._findBlockEndIndex(source, lineOffsets[i]);
      }

      // Constructor parameter properties match
      const ctorMatch = line.match(/constructor\s*\(([^)]*)\)/);
      if (ctorMatch && currentClass) {
        constructorArgs = this._parseParams(ctorMatch[1]);
        for (const p of constructorArgs) {
          if (!['string', 'number', 'boolean', 'any', 'unknown'].includes(p.param_type)) {
            dependencies[p.param_type] = 'contract_sha256:discovered';
          }
        }
      }

      // Standalone function match (when outside class)
      const fnHeadMatch = !currentClass && line.match(
        /^(?:export\s+(?:default\s+)?)?(?:async\s+)?function(?:\s+(\w+))?\s*(?:<[^;{]+?>)?\s*\(/
      );
      let fnDeclData = null;
      if (fnHeadMatch) {
        const headStartInRaw = lines[i].indexOf(fnHeadMatch[0]);
        const openParenOffset = lineOffsets[i] + headStartInRaw + fnHeadMatch[0].length - 1;
        const rawParams = this._extractBalancedParen(source, openParenOffset);
        if (rawParams !== null) {
          const afterClose = openParenOffset + rawParams.length + 2;
          const tailMatch = source.slice(afterClose).match(/^\s*(?::\s*([^{;]+?))?\s*(\{|;)/);
          if (tailMatch && tailMatch[2] === '{') {
            fnDeclData = {
              name: fnHeadMatch[1] || 'default',
              rawParams,
              returnType: tailMatch[1] ? tailMatch[1].trim() : null,
              braceOffset: afterClose + tailMatch[0].length - 1
            };
          }
        }
      }
      const arrowMatch = !currentClass && !fnHeadMatch && line.match(
        /^(?:export\s+)?(?:const|let|var)\s+(\w+)(?:\s*:\s*[^=;\n]+(?:=>[^=;\n]+)*)?\s*=\s*(?:async\s+)?(?:\(([^)]*)\)|(\w+))\s*(?::\s*([^=>\{]+))?\s*=>(\s*\{)?/
      );

      if (fnDeclData || arrowMatch) {
        const fnName = (fnDeclData ? fnDeclData.name : arrowMatch[1]) || 'default';
        if (!['if', 'for', 'while', 'switch', 'catch'].includes(fnName)) {
          let rawParamsStr = '';
          let returnType = null;
          let fnBody = '';
          let fnEndOffset = lineOffsets[i] + lines[i].length;
          let returnedCallableParams = [];

          if (fnDeclData) {
            rawParamsStr = fnDeclData.rawParams;
            returnType = fnDeclData.returnType;
            fnBody = this._extractBracedBody(source, fnDeclData.braceOffset);
            const openIdx = source.indexOf('{', fnDeclData.braceOffset);
            if (openIdx >= 0) {
              fnEndOffset = openIdx + fnBody.length + 1;
            }
            returnedCallableParams = this._extractReturnedCallableParams(fnBody, returnType);
          } else {
            rawParamsStr = arrowMatch[2] !== undefined ? arrowMatch[2] : (arrowMatch[3] || '');
            returnType = arrowMatch[4] ? arrowMatch[4].trim() : null;
            const arrowIdxInLine = lines[i].indexOf('=>');
            const arrowEndOffset = lineOffsets[i] + (arrowIdxInLine >= 0 ? arrowIdxInLine + 2 : lines[i].length);
            if (arrowMatch[5]) {
              fnBody = this._extractBracedBody(source, arrowEndOffset);
              const openIdx = source.indexOf('{', arrowEndOffset);
              if (openIdx >= 0) {
                fnEndOffset = openIdx + fnBody.length + 1;
              }
              returnedCallableParams = this._extractReturnedCallableParams(fnBody, returnType);
            } else {
              const curried = this._extractCurriedArrowBody(source.slice(arrowEndOffset));
              if (curried) {
                fnBody = curried.fullOuterBody;
                fnEndOffset = arrowEndOffset + fnBody.length;
                returnedCallableParams = this._enrichReturnedCallableFromType(curried.innerParams, returnType);
              } else {
                fnBody = source.slice(arrowEndOffset).split('\n')[0] || '';
                fnEndOffset = arrowEndOffset + fnBody.length;
                returnedCallableParams = this._extractReturnedCallableFromType(returnType);
              }
            }
          }

          if (!returnType) {
            returnType = this._inferNewReturnType(fnBody);
          }
          const params = this._parseParams(rawParamsStr);
          this._applyJsdocParams(params, i + 1, jsdocByEndLine);
          this._extractParamConstraints(fnBody, params);
          const meta = this._extractBodyMetadata(fnBody, params, []);
          const startLine = i + 1;
          const endLine = Math.max(startLine, this._lineAtOffset(source, fnEndOffset));
          targets.push({
            id: fnName,
            kind: 'function',
            signature: {
              constructor_args: [],
              parameters: params,
              return_type: returnType,
              is_abstract: false,
              returned_callable_params: this._toIrParams(returnedCallableParams)
            },
            detected_side_effects: meta.sideEffects,
            relational_constraints: meta.relational_constraints,
            sequential_mock_targets: meta.sequential_mock_targets,
            has_catch_block: meta.has_catch_block,
            emitted_events: meta.emitted_events,
            reads_props: [],
            writes_props: [],
            mock_call_hints: [],
            line_range: [startLine, endLine],
            scenarios: []
          });
        }
      }

      // Method match
      const methodMatch = line.match(/(?:public\s+|static\s+|async\s+|override\s+)*(\w+)\s*(?:<[^>]+>)?\s*\(([^)]*)\)\s*(?::\s*([^\{]+))?\s*\{/);
      if (methodMatch && currentClass) {
        const methodName = methodMatch[1];
        if (!['if', 'for', 'while', 'switch', 'catch', 'constructor'].includes(methodName) && !methodName.startsWith('_')) {
          const isStatic = line.includes('static ');
          const params = this._parseParams(methodMatch[2]);
          this._applyJsdocParams(params, i + 1, jsdocByEndLine);

          let returnType = methodMatch[3] ? methodMatch[3].trim() : null;
          const matchInRaw = lines[i].indexOf(methodMatch[0]);
          const bodyBraceOffset = matchInRaw >= 0
            ? lineOffsets[i] + matchInRaw + methodMatch[0].length - 1
            : lineOffsets[i];
          const methodBody = this._extractBracedBody(source, bodyBraceOffset);
          if (!returnType) {
            returnType = this._inferNewReturnType(methodBody);
          }
          const returnedCallableParams = this._extractReturnedCallableParams(methodBody, returnType);
          this._extractParamConstraints(methodBody, params);
          const meta = this._extractBodyMetadata(methodBody, params, constructorArgs);
          const startLine = i + 1;
          const openIdx = source.indexOf('{', bodyBraceOffset);
          const endOffset = openIdx >= 0 ? openIdx + methodBody.length + 1 : lineOffsets[i] + lines[i].length;
          const endLine = Math.max(startLine, this._lineAtOffset(source, endOffset));

          targets.push({
            id: `${currentClass}.${methodName}`,
            kind: isStatic ? 'function' : 'method',
            signature: {
              constructor_args: constructorArgs,
              parameters: params,
              return_type: returnType,
              is_abstract: currentClassIsAbstract,
              returned_callable_params: this._toIrParams(returnedCallableParams)
            },
            detected_side_effects: meta.sideEffects,
            relational_constraints: meta.relational_constraints,
            sequential_mock_targets: meta.sequential_mock_targets,
            has_catch_block: meta.has_catch_block,
            emitted_events: meta.emitted_events,
            reads_props: meta.reads_props,
            writes_props: meta.writes_props,
            mock_call_hints: meta.mock_call_hints,
            line_range: [startLine, endLine],
            scenarios: []
          });
        }
      }
    }

    // Bottom-of-file export promotion: `export { Local as Alias }` renames the target id prefix.
    const exportListRe = /^\s*export\s*\{([^}]*)\}\s*(from\b)?/gm;
    let exm;
    while ((exm = exportListRe.exec(source)) !== null) {
      if (exm[2]) continue;
      for (const rawItem of exm[1].split(',')) {
        const item = rawItem.trim();
        if (!item || item.startsWith('type ')) continue;
        const parts = item.split(/\s+as\s+/);
        const local = parts[0].trim();
        const alias = (parts[1] || parts[0]).trim();
        if (!alias || alias === 'default' || alias === local) continue;
        for (const t of targets) {
          if (t.id === local) t.id = alias;
          else if (t.id.startsWith(local + '.')) t.id = alias + t.id.slice(local.length);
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

  _lineAtOffset(source, offset) {
    const hi = Math.max(0, Math.min(offset, source.length));
    let count = 1;
    for (let i = 0; i < hi; i++) {
      if (source.charCodeAt(i) === 10) count++;
    }
    return count;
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
    const delRe = /\bdelete\s+this\.([A-Za-z_][A-Za-z0-9_]*)/g;
    while ((m = delRe.exec(body)) !== null) {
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

  _findBlockEndIndex(source, fromIndex) {
    const openIdx = source.indexOf('{', fromIndex);
    if (openIdx === -1) return -1;
    let depth = 0;
    for (let i = openIdx; i < source.length; i++) {
      const ch = source[i];
      if (ch === '{') depth++;
      else if (ch === '}') {
        depth--;
        if (depth === 0) return i + 1;
      }
    }
    return source.length;
  }

  _splitTopLevelCommas(s) {
    const parts = [];
    let depthAngle = 0, depthParen = 0, depthBrace = 0, depthBracket = 0;
    let inSq = false, inDq = false, prevBs = false;
    let start = 0;
    for (let i = 0; i < s.length; i++) {
      const ch = s[i];
      if (prevBs) { prevBs = false; continue; }
      if ((inSq || inDq) && ch === '\\') { prevBs = true; continue; }
      if (!inDq && ch === "'") inSq = !inSq;
      else if (!inSq && ch === '"') inDq = !inDq;
      else if (!inSq && !inDq) {
        if (ch === '<') depthAngle++;
        else if (ch === '>' && (i === 0 || s[i - 1] !== '=')) depthAngle = Math.max(0, depthAngle - 1);
        else if (ch === '(') depthParen++;
        else if (ch === ')') depthParen = Math.max(0, depthParen - 1);
        else if (ch === '{') depthBrace++;
        else if (ch === '}') depthBrace = Math.max(0, depthBrace - 1);
        else if (ch === '[') depthBracket++;
        else if (ch === ']') depthBracket = Math.max(0, depthBracket - 1);
        else if (ch === ',' && depthAngle === 0 && depthParen === 0 && depthBrace === 0 && depthBracket === 0) {
          parts.push(s.slice(start, i));
          start = i + 1;
        }
      }
    }
    if (start <= s.length) parts.push(s.slice(start));
    return parts;
  }

  _splitFirstTopLevel(s, target) {
    let depthAngle = 0, depthParen = 0, depthBrace = 0, depthBracket = 0;
    let inSq = false, inDq = false, prevBs = false;
    for (let i = 0; i < s.length; i++) {
      const ch = s[i];
      if (prevBs) { prevBs = false; continue; }
      if ((inSq || inDq) && ch === '\\') { prevBs = true; continue; }
      if (!inDq && ch === "'") inSq = !inSq;
      else if (!inSq && ch === '"') inDq = !inDq;
      else if (!inSq && !inDq) {
        if (ch === target && depthAngle === 0 && depthParen === 0 && depthBrace === 0 && depthBracket === 0) {
          if (target === '=' && s[i + 1] === '>') { i++; continue; }
          return [s.slice(0, i), s.slice(i + 1)];
        }
        if (ch === '<') depthAngle++;
        else if (ch === '>' && (i === 0 || s[i - 1] !== '=')) depthAngle = Math.max(0, depthAngle - 1);
        else if (ch === '(') depthParen++;
        else if (ch === ')') depthParen = Math.max(0, depthParen - 1);
        else if (ch === '{') depthBrace++;
        else if (ch === '}') depthBrace = Math.max(0, depthBrace - 1);
        else if (ch === '[') depthBracket++;
        else if (ch === ']') depthBracket = Math.max(0, depthBracket - 1);
      }
    }
    return null;
  }

  _splitTopLevelArrow(s) {
    let depthAngle = 0, depthParen = 0, depthBrace = 0, depthBracket = 0;
    let inSq = false, inDq = false, prevBs = false;
    for (let i = 0; i < s.length; i++) {
      const ch = s[i];
      if (prevBs) { prevBs = false; continue; }
      if ((inSq || inDq) && ch === '\\') { prevBs = true; continue; }
      if (!inDq && ch === "'") inSq = !inSq;
      else if (!inSq && ch === '"') inDq = !inDq;
      else if (!inSq && !inDq) {
        if (ch === '=' && s[i + 1] === '>' && depthAngle === 0 && depthParen === 0 && depthBrace === 0 && depthBracket === 0) {
          return [s.slice(0, i), s.slice(i + 2)];
        }
        if (ch === '<') depthAngle++;
        else if (ch === '>' && (i === 0 || s[i - 1] !== '=')) depthAngle = Math.max(0, depthAngle - 1);
        else if (ch === '(') depthParen++;
        else if (ch === ')') depthParen = Math.max(0, depthParen - 1);
        else if (ch === '{') depthBrace++;
        else if (ch === '}') depthBrace = Math.max(0, depthBrace - 1);
        else if (ch === '[') depthBracket++;
        else if (ch === ']') depthBracket = Math.max(0, depthBracket - 1);
      }
    }
    return null;
  }

  _unwrapPromiseType(t) {
    const trimmed = t.trim();
    if (!trimmed.startsWith('Promise<')) return trimmed;
    let depth = 1;
    for (let i = 8; i < trimmed.length; i++) {
      if (trimmed[i] === '<') depth++;
      else if (trimmed[i] === '>') {
        depth--;
        if (depth === 0) {
          return i === trimmed.length - 1 ? trimmed.slice(8, i).trim() : trimmed;
        }
      }
    }
    return trimmed;
  }

  _extractCbReturnFromType(paramType) {
    const arrow = this._splitTopLevelArrow(paramType);
    if (!arrow) return null;
    const ret = this._unwrapPromiseType(arrow[1]).trim();
    if (!ret || ['void', 'never', 'any', 'unknown'].includes(ret.toLowerCase())) return null;
    return ret;
  }

  _parseParams(rawParamsStr) {
    const params = [];
    const cleaned = (rawParamsStr || '').replace(/@\w+(?:\([^)]*\))?\s*/g, '');
    for (const raw of this._splitTopLevelCommas(cleaned)) {
      const trimmed = raw.trim();
      if (!trimmed) continue;
      const withoutMod = trimmed.replace(/^(?:(?:public|private|protected|readonly)\s+)+/, '').replace(/^\.\.\./, '').trim();
      const isVariadic = trimmed.replace(/^(?:(?:public|private|protected|readonly)\s+)+/, '').startsWith('...');
      const colonSplit = this._splitFirstTopLevel(withoutMod, ':');
      const leftOfColon = colonSplit ? colonSplit[0].trim() : withoutMod;
      const typeAndDef = colonSplit ? colonSplit[1].trim() : null;
      const namePart = leftOfColon.split('=')[0].trim();
      const isOptional = namePart.endsWith('?') || this._splitFirstTopLevel(withoutMod, '=') !== null;
      const pName = namePart.replace(/\?$/, '').trim();
      let pType = 'any';
      if (typeAndDef !== null) {
        const eqSplit = this._splitFirstTopLevel(typeAndDef, '=');
        pType = (eqSplit ? eqSplit[0] : typeAndDef).trim() || 'any';
      }
      const constraints = [];
      if (isVariadic) constraints.push('variadic');
      if (pType === 'number') constraints.push('finite');
      else if (pType === 'string' && !isOptional) constraints.push('non-empty');
      const cbRet = this._extractCbReturnFromType(pType);
      if (cbRet) constraints.push(`cb_return:${cbRet}`);
      params.push({ name: pName, param_type: pType, constraints, default_value: null });
    }
    return params;
  }

  _toIrParams(params) {
    return (params || []).map(p => ({
      name: p.name,
      type: p.param_type,
      constraints: p.constraints,
      default_value: p.default_value
    }));
  }

  _inferNewReturnType(body) {
    if (!body) return null;
    const m = body.match(/\breturn\s+new\s+([A-Z][A-Za-z0-9_]*)\s*\(/);
    return m ? m[1] : null;
  }

  _extractReturnedCallableFromType(returnType) {
    if (!returnType) return [];
    const arrow = this._splitTopLevelArrow(returnType);
    if (!arrow) return [];
    const lhs = arrow[0].trim();
    if (lhs.startsWith('(') && lhs.endsWith(')')) {
      const inner = this._extractBalancedParen(lhs, 0);
      if (inner !== null && inner.length + 2 === lhs.length) {
        return this._parseParams(inner);
      }
    }
    return [];
  }

  _enrichReturnedCallableFromType(params, returnType) {
    const fb = this._extractReturnedCallableFromType(returnType);
    if (!params.length) return fb;
    if (params.length === fb.length) {
      for (let i = 0; i < params.length; i++) {
        if (params[i].param_type === 'any' && fb[i].param_type !== 'any') {
          params[i].param_type = fb[i].param_type;
          if (params[i].param_type === 'number' && !params[i].constraints.includes('finite')) {
            params[i].constraints.push('finite');
          } else if (params[i].param_type === 'string' && !params[i].constraints.includes('non-empty')) {
            params[i].constraints.push('non-empty');
          }
          for (const c of fb[i].constraints) {
            if (c.startsWith('cb_return:') && !params[i].constraints.includes(c)) {
              params[i].constraints.push(c);
            }
          }
        }
      }
    }
    return params;
  }

  _extractCurriedArrowBody(rhsRaw) {
    const wsLen = rhsRaw.length - rhsRaw.trimStart().length;
    const rhs = rhsRaw.slice(wsLen);
    const asyncMatch = rhs.match(/^async\s+/);
    const afterAsync = asyncMatch ? rhs.slice(asyncMatch[0].length) : rhs;
    let innerRawParams = '';
    let afterParamsOffset = 0;
    if (afterAsync.startsWith('(')) {
      const raw = this._extractBalancedParen(afterAsync, 0);
      if (raw === null) return null;
      innerRawParams = raw;
      afterParamsOffset = (asyncMatch ? asyncMatch[0].length : 0) + raw.length + 2;
    } else {
      const idMatch = afterAsync.match(/^(\w+)/);
      if (!idMatch) return null;
      innerRawParams = idMatch[1];
      afterParamsOffset = (asyncMatch ? asyncMatch[0].length : 0) + idMatch[0].length;
    }
    const tailMatch = rhs.slice(afterParamsOffset).match(/^\s*(?::\s*[^=>{]+)?\s*=>\s*(\{)?/);
    if (!tailMatch) return null;
    const tailEnd = afterParamsOffset + tailMatch[0].length;
    const innerParams = this._parseParams(innerRawParams);
    let innerBody = '';
    let fullOuterBody = '';
    if (tailMatch[1]) {
      const braceIdx = tailEnd - 1;
      innerBody = this._extractBracedBody(rhs, braceIdx);
      const outerEnd = Math.min(rhs.length, braceIdx + 1 + innerBody.length + 1);
      fullOuterBody = rhs.slice(0, outerEnd);
    } else {
      innerBody = rhs.slice(tailEnd).split('\n')[0] || '';
      fullOuterBody = rhs.slice(0, tailEnd + innerBody.length);
    }
    this._extractParamConstraints(innerBody, innerParams);
    return { fullOuterBody, innerParams };
  }

  _extractReturnedCallableParams(body, returnType) {
    if (body) {
      const retHeadRe = /\breturn\s+(?:async\s+)?(?:\(|function(?:\s+\w+)?\s*\()/g;
      let m;
      while ((m = retHeadRe.exec(body)) !== null) {
        const openParen = m.index + m[0].length - 1;
        const rawParams = this._extractBalancedParen(body, openParen);
        if (rawParams === null) continue;
        const afterClose = openParen + rawParams.length + 2;
        const isFnKw = m[0].includes('function');
        let innerBody = '';
        if (isFnKw) {
          const tMatch = body.slice(afterClose).match(/^\s*(?::\s*[^{]+)?\s*\{/);
          if (!tMatch) continue;
          innerBody = this._extractBracedBody(body, afterClose + tMatch[0].length - 1);
        } else {
          const tMatch = body.slice(afterClose).match(/^\s*(?::\s*[^=>{]+)?\s*=>\s*(\{)?/);
          if (!tMatch) continue;
          const afterArrow = afterClose + tMatch[0].length;
          innerBody = tMatch[1]
            ? this._extractBracedBody(body, afterArrow - 1)
            : (body.slice(afterArrow).split('\n')[0] || '');
        }
        const innerParams = this._parseParams(rawParams);
        this._extractParamConstraints(innerBody, innerParams);
        return this._enrichReturnedCallableFromType(innerParams, returnType);
      }
    }
    return this._extractReturnedCallableFromType(returnType);
  }

  _extractParamConstraints(body, params) {
    if (!body || !params || !params.length) return;
    const builtinProps = new Set([
      'length', 'map', 'filter', 'forEach', 'push', 'pop', 'slice', 'splice',
      'reduce', 'find', 'some', 'every', 'includes', 'indexOf', 'lastIndexOf',
      'join', 'concat', 'flatMap', 'toString', 'valueOf', 'hasOwnProperty',
      'constructor', 'trim', 'startsWith', 'endsWith', 'replace', 'split',
      'toLowerCase', 'toUpperCase', 'charCodeAt', 'charAt', 'codePointAt',
      'substring', 'substr', 'repeat', 'match', 'search', 'padStart', 'padEnd',
      'at', 'exec', 'test', 'call', 'apply', 'bind', 'get', 'set', 'has', 'delete',
      'keys', 'values', 'entries', 'size'
    ]);
    for (const p of params) {
      if (!p.name || p.name.includes(' ')) continue;
      const esc = p.name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
      const ptLower = (p.param_type || '').toLowerCase();

      if (!['string', 'number', 'boolean'].includes(ptLower)) {
        const propRe = new RegExp(`\\b${esc}\\??\\.([A-Za-z_][A-Za-z0-9_]*)`, 'g');
        let pm;
        let propCount = 0;
        while ((pm = propRe.exec(body)) !== null) {
          const rest = body.slice(pm.index + pm[0].length).trimStart();
          if (rest.startsWith('(')) continue;
          const field = pm[1];
          if (builtinProps.has(field)) continue;
          const c = `prop:${field}`;
          if (!p.constraints.includes(c)) {
            p.constraints.push(c);
            if (++propCount >= 8) break;
          }
        }
      }

      const isCallable = ['any', 'unknown', 'function'].includes(ptLower)
        || (p.param_type || '').includes('=>')
        || ptLower.includes('callback') || ptLower.includes('callable')
        || ptLower.includes('predicate') || ptLower.includes('handler');
      if (isCallable && !p.constraints.some(c => c.startsWith('cb_return:'))) {
        const inferred = this._inferCbReturnFromBody(body, esc);
        if (inferred) p.constraints.push(`cb_return:${inferred}`);
      }

      if (ptLower.includes('string') || ptLower === 'any' || ptLower === 'unknown') {
        for (const s of this._extractStructSamples(body, esc)) {
          const c = `struct_sample:${s}`;
          if (!p.constraints.includes(c)) p.constraints.push(c);
        }
      }

      // Runtime type guards (`typeof param ===/!== '...'`, `Array.isArray(param)`, `param instanceof Class`)
      const typeofRe = new RegExp(`typeof\\s+${esc}\\s*[!=]==?\\s*['"](function|array|string|number|boolean|object)['"]`, 'g');
      let tm;
      while ((tm = typeofRe.exec(body)) !== null) {
        const c = `type_guard:${tm[1]}`;
        if (!p.constraints.includes(c)) p.constraints.push(c);
      }
      if (new RegExp(`\\bArray\\.isArray\\s*\\(\\s*${esc}\\s*\\)`).test(body)) {
        if (!p.constraints.includes('type_guard:array')) p.constraints.push('type_guard:array');
      }
      const instRe = new RegExp(`\\b${esc}\\s+instanceof\\s+([A-Za-z_][A-Za-z0-9_]*)\\b`, 'g');
      let im;
      while ((im = instRe.exec(body)) !== null) {
        const c = `instanceof:${im[1]}`;
        if (!p.constraints.includes(c)) p.constraints.push(c);
      }
    }
  }

  _collectJsdocParams(source) {
    const byEndLine = new Map();
    const docRe = /\/\*\*([\s\S]*?)\*\//g;
    const paramRe = /@param\s+\{([^}]+)\}\s+(\[?\s*(?:\.\.\.)?[A-Za-z_$][A-Za-z0-9_$]*[^\s\]]*\]?)/g;
    let m;
    while ((m = docRe.exec(source)) !== null) {
      const endLine = this._lineAtOffset(source, m.index + m[0].length);
      const pmap = new Map();
      let pm;
      paramRe.lastIndex = 0;
      while ((pm = paramRe.exec(m[1])) !== null) {
        let rawName = pm[2].trim().replace(/^\[|\]$/g, '').trim();
        const eqIdx = rawName.indexOf('=');
        if (eqIdx !== -1) rawName = rawName.slice(0, eqIdx).trim();
        rawName = rawName.replace(/^\.\.\./, '');
        if (rawName.includes('.')) {
          const base = rawName.split('.')[0];
          if (base && !pmap.has(base)) pmap.set(base, 'object');
          continue;
        }
        const mapped = this._mapJsdocType(pm[1]);
        if (rawName && mapped) pmap.set(rawName, mapped);
      }
      if (pmap.size > 0) byEndLine.set(endLine, pmap);
    }
    return byEndLine;
  }

  _mapJsdocType(raw) {
    let ty = (raw || '').trim();
    if (ty.startsWith('(') && ty.endsWith(')') && ty.length >= 2) ty = ty.slice(1, -1);
    ty = ty.replace(/^[?!]+/, '').replace(/=$/, '');
    const mapOne = (p) => {
      const pt = p.trim().replace(/^[?!]+/, '');
      if (pt === 'number' || pt === 'Number') return 'number';
      if (pt === 'string' || pt === 'String') return 'string';
      if (pt === 'boolean' || pt === 'Boolean') return 'boolean';
      if (pt === 'Object' || pt === 'object') return 'object';
      if (pt === 'Function' || pt === 'function') return 'Function';
      if (pt === 'Array' || pt === 'Array.<*>' || pt.startsWith('Array.<') || pt.startsWith('Array<')) return 'array';
      if (pt === '*') return 'any';
      return pt;
    };
    return ty.split('|').map(mapOne).filter(Boolean).join('|');
  }

  _applyJsdocParams(params, declLine, jsdocByEndLine) {
    let pmap = null;
    for (let delta = 0; delta <= 4; delta++) {
      if (jsdocByEndLine.has(declLine - delta)) {
        pmap = jsdocByEndLine.get(declLine - delta);
        break;
      }
    }
    if (!pmap) return;
    for (const p of params) {
      if (p.param_type !== 'any') continue;
      const jsTy = pmap.get(p.name);
      if (!jsTy || jsTy === 'any') continue;
      p.param_type = jsTy;
      if (jsTy === 'number' && !p.constraints.includes('finite')) p.constraints.push('finite');
    }
  }

  _inferCbReturnFromBody(body, esc) {
    if (new RegExp(`for\\s*\\([^)]*\\bof\\s+${esc}\\s*\\(|\\b${esc}\\s*\\([^)]*\\)\\.(?:map|filter|forEach)\\s*\\(`).test(body)) {
      return 'array';
    }
    if (new RegExp(`\\b${esc}\\s*\\([^)]*\\)\\.(?:length|trim|split|startsWith|endsWith|toLowerCase|toUpperCase)\\b`).test(body)) {
      return 'string';
    }
    if (new RegExp(`\\b${esc}\\s*\\([^)]*\\)\\s*(?:[+\\-*/]|===?\\s*-?\\d|[<>]=?\\s*-?\\d)`).test(body)) {
      return 'number';
    }
    if (new RegExp(`if\\s*\\(\\s*!?\\s*\\b${esc}\\s*\\([^)]*\\)\\s*(?:\\)|&&|\\|\\|)|\\b${esc}\\s*\\([^)]*\\)\\s*\\?`).test(body)) {
      return 'boolean';
    }
    return null;
  }

  _extractStructSamples(body, esc) {
    const unesc = s => s.replace(/\\n/g, '\n').replace(/\\t/g, '\t').replace(/\\r/g, '\r');
    const collect = (re, accept) => {
      const arr = [];
      let m;
      while ((m = re.exec(body)) !== null) {
        if (accept && !accept(m)) continue;
        const tok = unesc(m[1]);
        if (!arr.includes(tok)) arr.push(tok);
      }
      return arr;
    };
    const splitDelims = collect(new RegExp(`\\b${esc}\\.split\\s*\\(\\s*['"]([^'"]{1,8})['"]`, 'g'));
    const guardsThrow = (end) => {
      const tail = body.slice(end, end + 160);
      const stmtEnd = tail.includes(';') ? tail.indexOf(';') : tail.length;
      const b = tail.indexOf('{');
      const afterIf = b !== -1 && b < stmtEnd + 40 ? tail.slice(b) : '';
      const t = afterIf.indexOf('throw ');
      const r = afterIf.indexOf('return ');
      return t !== -1 && (r === -1 || t < r);
    };
    const searchTokens = collect(new RegExp(`\\b${esc}\\.(?:indexOf|lastIndexOf|includes)\\s*\\(\\s*['"]([^'"]{1,16})['"]`, 'g'), (m) => !m[1].includes('\\\\') && !guardsThrow(m.index + m[0].length));
    const prefixes = collect(new RegExp(`\\b${esc}\\.startsWith\\s*\\(\\s*['"]([^'"]{1,16})['"]`, 'g'));
    const suffixes = collect(new RegExp(`\\b${esc}\\.endsWith\\s*\\(\\s*['"]([^'"]{1,16})['"]`, 'g'));

    const allDelims = [...splitDelims];
    for (const t of searchTokens) {
      if (!allDelims.includes(t)) allDelims.push(t);
    }
    if (!allDelims.length && !prefixes.length && !suffixes.length) return [];
    const prefix = prefixes[0] || '';
    const suffix = suffixes[0] || '';
    const core1 = allDelims.length >= 2
      ? `a${allDelims[1]}1${allDelims[0]}b${allDelims[1]}2`
      : (allDelims.length === 1 ? `a${allDelims[0]}b` : 'a');
    const out = [];
    const s1 = `${prefix}${core1}${suffix}`.slice(0, 64);
    if (s1) out.push(s1);
    let s2 = null;
    if (prefixes.length >= 2) s2 = `${prefixes[1]}${core1}${suffix}`;
    else if (suffixes.length >= 2) s2 = `${prefix}${core1}${suffixes[1]}`;
    else if (allDelims.length >= 3) s2 = `${prefix}a${allDelims[2]}b${suffix}`;
    else if (allDelims.length === 2) s2 = `${prefix}a${allDelims[0]}b${suffix}`;
    if (s2) {
      s2 = s2.slice(0, 64);
      if (s2 && !out.includes(s2)) out.push(s2);
    }
    return out;
  }
}

module.exports = { Worker };
