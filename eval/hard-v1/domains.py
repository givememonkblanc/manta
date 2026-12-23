"""Authored contracts. Examples are (input, expected output); mutation pairs are precise edits."""
DOMAINS = {}


def domain(name, contract, examples, faults):
    def register(fn):
        DOMAINS[name] = (contract, examples, faults, fn)
        return fn
    return register


@domain("revision-feed",
    "Rows [key,revision,value] may arrive out of order. Per key accept only strictly newer revisions; first wins ties. Null deletes but retains its revision. Return live [key,value] pairs sorted by key.",
    [([], []), ([["z",2,0]], [["z",0]]), ([["a",2,"x"],["a",2,"y"]], [["a","x"]]),
     ([["b",4,None],["b",3,"late"],["a",1,False]], [["a",False]]),
     ([["b",2,None],["b",3,"back"],["a",0,""]], [["a",""],["b","back"]])],
    [("rev > latest[k][0]", "rev >= latest[k][0]"), ("if v is not None", "if v"), ("or rev > latest[k][0]", "or True")])
def revision_feed(p):
    latest = {}
    for k, rev, v in p:
        if k not in latest or rev > latest[k][0]:
            latest[k] = (rev, v)
    return [[k, v] for k, (_, v) in sorted(latest.items()) if v is not None]


@domain("calendar-capacity",
    "Half-open reservations [start,end,units] have nonnegative units. Return maximal sorted half-open intervals where total units are strictly above limit. Merge adjacent violating intervals even if load changes. Ignore empty ranges.",
    [([2,[]], []), ([2,[[0,4,2]]], []), ([1,[[0,2,2],[2,4,3]]], [[0,4]]),
     ([2,[[0,5,2],[1,2,1],[3,4,1],[1,1,9]]], [[1,2],[3,4]]),
     ([0,[[-2,0,1],[1,2,1]]], [[-2,0],[1,2]])],
    [("load > limit", "load >= limit"), ("out[-1][1] == a", "False"), ("delta.get(b, 0) - n", "delta.get(b, 0) + n")])
def calendar_capacity(p):
    limit, rows = p
    delta = {}
    for a,b,n in rows:
        if a < b:
            delta[a] = delta.get(a, 0) + n
            delta[b] = delta.get(b, 0) - n
    times = sorted(delta)
    out = []
    load = 0
    for a,b in zip(times,times[1:]):
        load += delta[a]
        if load > limit:
            if out and out[-1][1] == a:
                out[-1][1] = b
            else:
                out.append([a,b])
    return out


@domain("grouped-checkpoint",
    "For each partition start at a supplied next offset (unknown partitions start at 0). Consume acknowledgements [partition,offset] in arbitrary order. Only contiguous acknowledgements advance next. Return [partition,next,pending sorted] including initially known idle partitions.",
    [([{},[]],[]), ([{"a":7},[]],[["a",7,[]]]), ([{},[["b",2],["b",2]]],[["b",0,[2]]]),
     ([{"x":2},[["x",1],["x",3],["x",2],["y",0]]],[["x",4,[]],["y",1,[]]]),
     ([{},[["p",1],["p",3],["p",0],["p",1]]],[["p",2,[3]]])],
    [("off >= cursor[k]", "off > cursor[k]"), ("while cursor[k] in pending[k]:", "if cursor[k] in pending[k]:"), ("if off >= cursor[k]:", "if True:")])
def grouped_checkpoint(p):
    initial, rows = p
    cursor = initial.copy()
    pending = {k:set() for k in cursor}
    for k,off in rows:
        cursor.setdefault(k,0)
        pending.setdefault(k,set())
        if off >= cursor[k]:
            pending[k].add(off)
        while cursor[k] in pending[k]:
            pending[k].remove(cursor[k])
            cursor[k] += 1
    return [[k,cursor[k],sorted(pending[k])] for k in sorted(cursor)]


@domain("overlay-config",
    "Apply JSON object layers left to right. Nested objects merge recursively, arrays/scalars replace, and a null object member deletes that key. Replacing a scalar with an object starts empty. Do not strip null array elements.",
    [([],{}), ([{"a":False}],{"a":False}), ([{"n":{"a":1,"b":2}},{"n":{"a":None,"c":0}}],{"n":{"b":2,"c":0}}),
     ([{"n":1,"v":[3]},{"n":{"x":None},"v":[None,2]}],{"n":{},"v":[None,2]}),
     ([{"x":{"y":1}},{"x":None},{"x":{"z":[]}}],{"x":{"z":[]}})],
    [("out.pop(k,None)", "pass"), ("merge(out.get(k),v)", "merge(None,v)"), ("elif isinstance(v,dict):","elif isinstance(v,dict) and isinstance(out.get(k),dict):")])
def overlay_config(p):
    def merge(base, layer):
        out = base.copy() if isinstance(base,dict) else {}
        for k,v in layer.items():
            if v is None:
                out.pop(k,None)
            elif isinstance(v,dict):
                out[k] = merge(out.get(k),v)
            else:
                out[k] = v
        return out
    result = {}
    for layer in p:
        result = merge(result,layer)
    return result


@domain("lease-timeline",
    "Process [time,worker,request,duration] in chronological order. A previously granted request ID is never granted again. Busy workers reject without consuming the ID. A worker is free at expiry; duration zero occupies no future time. Return granted request IDs in order.",
    [([],[]), ([[0,"a","x",2]],["x"]), ([[0,"a","x",2],[1,"a","y",3],[2,"a","y",1]],["x","y"]),
     ([[0,"a","r",4],[1,"b","r",2],[2,"b","s",1]],["r","s"]),
     ([[0,"z","a",0],[0,"z","b",3],[1,"q","c",1]],["a","b","c"]), ([[5,"x","p",4],[6,"x","q",1]],["p"])],
    [("t < until.get(w,t)", "t <= until.get(w,t-1)"), ("req in granted", "False"), ("t + ttl", "ttl")])
def lease_timeline(p):
    granted = {}
    until = {}
    for t,w,req,ttl in p:
        if req in granted or t < until.get(w,t):
            continue
        granted[req] = True
        until[w] = t + ttl
    return list(granted)


@domain("line-framing",
    "Decode a list of hex-encoded UTF-8 byte chunks as one stream. Split on LF, strip exactly one CR immediately before LF, retain genuine empty lines and a nonempty final unterminated fragment. Preserve a trailing CR on an unterminated fragment. Input as a whole is valid UTF-8.",
    [([],[]), (["61"],["a"]), (["610d","0a0a","620d"],["a","","b\r"]),
     (["ed","959c0a","00"],["한","\x00"]), (["0d0d0a",""],["\r"])],
    [("row.removesuffix('\\r')", "row.rstrip('\\r')"), ("if parts[-1]:", "if True:"), ("bytes.fromhex(''.join(p)).decode()", "''.join(bytes.fromhex(x).decode() for x in p)")])
def line_framing(p):
    text = bytes.fromhex(''.join(p)).decode()
    parts = text.split('\n')
    lines = [row.removesuffix('\r') for row in parts[:-1]]
    if parts[-1]:
        lines.append(parts[-1])
    return lines


@domain("dependency-waves",
    "Given {job:[dependencies]}, emit sorted waves of jobs whose dependencies completed in previous waves, then a sorted list of blocked jobs. Unknown dependencies and cycles block their descendants; independent work still runs.",
    [({},[[],[]]), ({"b":[]},[[["b"]],[]]), ({"a":["x"],"b":[],"c":["a"]},[[["b"]],["a","c"]]),
     ({"a":["b"],"b":["a"],"c":[],"d":["c","c"]},[[["c"],["d"]],["a","b"]]),
     ({"z":[],"a":[],"b":["a","z"]},[[["a","z"],["b"]],[]])],
    [("set(p[k]) <= done", "(set(p[k]) & set(p)) <= done"), ("waves.append(wave)", "waves.append(list(reversed(wave)))"), ("if not wave:", "if len(wave) <= 1:")])
def dependency_waves(p):
    todo, done, waves = set(p), set(), []
    while todo:
        wave = sorted(k for k in todo if set(p[k]) <= done)
        if not wave:
            break
        waves.append(wave)
        done.update(wave)
        todo.difference_update(wave)
    return [waves,sorted(todo)]


@domain("relative-splices",
    "Apply edits [lo,hi,text] in original Unicode character coordinates, sorted by position; stable among point inserts and inserts before a replacement at the same start. Adjacent edits are legal. Return null for out-of-bounds or overlapping edits; never return a partial edit.",
    [(["abc",[]],"abc"), (["가bc",[[1,2,"!"]]],"가!c"), (["abcd",[[2,4,"R"],[0,2,"L"]]],"LR"),
     (["ab",[[1,2,"X"],[1,1,"A"],[1,1,"B"]]],"aABX"), (["abcd",[[1,3,"z"],[2,2,"Y"]]],None),
     (["a",[[0,2,""]]],None)],
    [("k[0] != k[1]", "k[0] == k[1]"), ("at <= a", "0 <= a"), ("b <= len(text)", "b <= len(text)+1")])
def relative_splices(p):
    text, edits = p
    out,at = [],0
    for a,b,s in sorted(edits,key=lambda k:(k[0],k[0] != k[1])):
        if not at <= a <= b <= len(text):
            return None
        out.extend((text[at:a],s))
        at = b
    return ''.join(out)+text[at:]


@domain("rolling-quota",
    "For each [time,account,weight] in nondecreasing time, accept iff accepted weights in (time-window,time] plus weight fit that account's limit. Same-time accepted events count. Rejections consume no quota. Return booleans.",
    [([5,2,[]],[]), ([5,2,[[0,"a",2]]],[True]), ([5,2,[[0,"a",2],[1,"a",1],[5,"a",1]]],[True,False,True]),
     ([2,3,[[1,"a",2],[1,"a",2],[1,"b",3],[2,"a",1]]],[True,False,True,True]),
     ([1,0,[[0,"q",0],[0,"q",1]]],[True,False])],
    [("s > t-window", "s >= t-window"), ("<= limit", "< limit"), ("if ok:", "if True:")])
def rolling_quota(p):
    window,limit,events = p
    history,out = {},[]
    for t,k,w in events:
        live = [(s,n) for s,n in history.get(k,[]) if s > t-window]
        ok = sum(n for _,n in live)+w <= limit
        if ok:
            live.append((t,w))
        history[k]=live
        out.append(ok)
    return out


@domain("ranked-ballots",
    "Instant runoff over supplied distinct candidates. Each ballot goes to its first still-active choice, ignoring unknowns/repeats. A strict majority of nonexhausted ballots wins. Otherwise eliminate ONE minimum candidate, lexicographically greatest on ties. If all ballots exhaust return null. Return [winner,eliminations].",
    [([[],[]],[None,[]]), ([["a"],[["a"]]],["a",[]]), ([["a","b"],[["a"],["b"]] ],["a",["b"]]),
     ([["a","b","c"],[["c","b"],["b"],["a"],["a"]] ],["a",["c","b"]]),
     ([["a","b"],[["x"],[]]],[None,[]]), ([["c","a"],[["x","c","c"],["c"],["a"]] ],["c",[]])],
    [("2*n > total", "2*n >= total"), ("loser = max(", "loser = min("), ("if not total:", "if not remaining:")])
def ranked_ballots(p):
    candidates, ballots = p
    remaining = set(candidates)
    dropped = []
    while remaining:
        counts = dict.fromkeys(sorted(remaining),0)
        for ballot in ballots:
            for c in ballot:
                if c in remaining:
                    counts[c] += 1
                    break
        total = sum(counts.values())
        if not total:
            break
        for c,n in counts.items():
            if 2*n > total:
                return [c,dropped]
        loser = max(c for c,n in counts.items() if n == min(counts.values()))
        remaining.remove(loser)
        dropped.append(loser)
    return [None,dropped]


@domain("sparse-chunks",
    "Reassemble an n-byte buffer from unordered [offset,hex] chunks. Equal overlapping bytes are legal. Return null for conflicting bytes, missing positions, or any chunk crossing a boundary (empty at n is legal). Otherwise return lowercase hex.",
    [([0,[]],""), ([2,[[0,"00ff"]]],"00ff"), ([3,[[1,"bbcc"],[0,"aabb"],[3,""]]],"aabbcc"),
     ([2,[[0,"aabb"],[1,"cc"]]],None), ([2,[[1,"00"]]],None), ([1,[[1,"ff"]]],None)],
    [("buf[i] != x","False"), ("if None in buf:", "if False:"), ("start <= n-len(data)", "start < n-len(data)")])
def sparse_chunks(p):
    n,chunks = p
    buf = [None]*n
    for start,h in chunks:
        data = bytes.fromhex(h)
        if not 0 <= start <= n-len(data):
            return None
        for i,x in enumerate(data,start):
            if buf[i] is not None and buf[i] != x:
                return None
            buf[i]=x
    if None in buf:
        return None
    return bytes(buf).hex()


@domain("blackout-gaps",
    "Inside half-open [lo,hi), return maximal free intervals of length at least minimum. Blackouts may overlap, touch or lie outside the window. Ignore inverted/empty blackouts. Minimum is positive.",
    [([0,1,1,[]],[[0,1]]), ([0,9,2,[[2,5],[4,7]]],[[0,2],[7,9]]),
     ([2,8,1,[[-1,4],[4,5],[10,12]]],[[5,8]]), ([-3,4,3,[[0,0],[2,1]]],[[-3,4]]),
     ([0,8,2,[[1,4],[2,3],[6,7]]],[[4,6]])],
    [("a-pos >= minimum","a-pos > minimum"), ("pos = max(pos,b)","pos = b"), ("if a >= b:","if a > b:")])
def blackout_gaps(p):
    lo,hi,minimum,blocks = p
    pos,out=lo,[]
    for x,y in sorted(blocks):
        a,b=max(lo,x),min(hi,y)
        if a >= b:
            continue
        if a-pos >= minimum:
            out.append([pos,a])
        pos = max(pos,b)
    if hi-pos >= minimum:
        out.append([pos,hi])
    return out


@domain("weighted-cycle",
    "Drain queues in the given lane order cyclically, up to each lane's positive integer quantum per visit, starting at lane 0. Stop at budget or exhaustion. Emit [lane,value] and per-lane counts consumed. Values including null are valid.",
    [([[],[],0],[[],[]]), ([[2],[["a"]],3],[[[0,"a"]],[1]]),
     ([[2,1],[[1,2,3],[8,9]],4],[[[0,1],[0,2],[1,8],[0,3]],[3,1]]),
     ([[2,3],[[],[None,0]],1],[[[1,None]],[0,1]]), ([[1],[["x"]],0],[[],[0]])],
    [("range(q)","range(1)"), ("len(out)==budget","False"), ("enumerate(weights)", "reversed(list(enumerate(weights)))")])
def weighted_cycle(p):
    weights,queues,budget=p
    used=[0]*len(weights)
    out=[]
    while len(out)<budget:
        before=len(out)
        for i,q in enumerate(weights):
            for _ in range(q):
                if used[i]==len(queues[i]) or len(out)==budget:
                    break
                out.append([i,queues[i][used[i]]])
                used[i]+=1
        if len(out)==before:
            break
    return [out,used]


@domain("cursor-page",
    "Rows [score,id] with unique ids sort by descending score then ascending id. A cursor has the same shape and need not exist. Return [page,next_cursor]; resume strictly after the cursor. Set next_cursor only when more rows exist. Size is positive.",
    [([[],None,2],[[],None]), ([[[1,"q"]],None,1],[[[1,"q"]],None]),
     ([[[3,"b"],[1,"x"],[3,"a"]],None,1],[[[3,"a"]],[3,"a"]]),
     ([[[5,"a"],[5,"c"],[4,"a"]],[5,"b"],1],[[[5,"c"]],[5,"c"]]),
     ([[[4,"z"],[1,"b"]],[4,"z"],2],[[[1,"b"]],None])],
    [("key(x)>key(cursor)", "key(x)>=key(cursor)"), ("-row[0]", "row[0]"), ("len(after)>size","len(after)>=size")])
def cursor_page(p):
    rows,cursor,size=p
    def key(row):
        return (-row[0],row[1])
    after=[x for x in sorted(rows,key=key) if cursor is None or key(x)>key(cursor)]
    page=after[:size]
    return [page,page[-1] if len(after)>size else None]


@domain("asof-join",
    "Join queries [key,t] to unordered observations [key,time,value]. Use the latest observation at or before t, last input row wins duplicate times. Reject observations older than tolerance (equality is allowed). Return one value per query, null when no match.",
    [([[],[],0],[]), ([[["k",1,3]],[["k",1]],0],[3]),
     ([[["b",1,"b"],["a",5,1],["a",2,0],["a",5,2]],[["a",4],["a",5],["b",4],["z",1]],2],[0,2,None,None]),
     ([[["x",0,False],["x",4,2]],[["x",3],["x",-1],["x",7]],3],[False,None,2])],
    [("t-tol <= s <= t","t-tol < s <= t"), ("t-tol <= s <= t","t-tol <= s < t"), ("(s,i,v)","(s,-i,v)")])
def asof_join(p):
    obs,queries,tol=p
    out=[]
    for k,t in queries:
        valid=[(s,i,v) for i,(key,s,v) in enumerate(obs) if k==key and t-tol <= s <= t]
        out.append(max(valid)[2] if valid else None)
    return out


@domain("fifo-lots",
    "Rows [lot,quantity] add a uniquely named lot. [null,n] consumes n units FIFO, reporting [lot,units] for that request. Insufficient stock reports null and leaves stock intact. Zero consumption reports an empty receipt. Return [receipts,remaining positive lots].",
    [([], [[],[]]), ([["a",2]], [[],[["a",2]]]), ([["a",2],["b",3],[None,4]],[[[["a",2],["b",2]]],[["b",1]]]),
     ([["a",2],[None,3],[None,2],[None,0]],[[None,[["a",2]],[]],[]]),
     ([["a",0],["b",1],[None,1]],[[[["b",1]]],[]])],
    [("if n>sum", "if n>=sum"), ("while n:", "while n and not receipt:"), ("stock.append([lot,n])","stock.insert(0,[lot,n])")])
def fifo_lots(p):
    stock,receipts=[],[]
    for lot,n in p:
        if lot is not None:
            if n:
                stock.append([lot,n])
            continue
        if n>sum(v for _,v in stock):
            receipts.append(None)
            continue
        receipt=[]
        while n:
            take=min(n,stock[0][1])
            receipt.append([stock[0][0],take])
            stock[0][1]-=take
            n-=take
            if not stock[0][1]:
                stock.pop(0)
        receipts.append(receipt)
    return [receipts,stock]


@domain("alias-resolution",
    "Resolve each queried name through a mapping. Unmapped names are terminals. A mapped null means retired. Report [terminal or null, hops]; a cycle reports [null,-1] including queries leading into the cycle. Hops include the transition to null.",
    [([{},[]],[]), ([{},["a"]],[["a",0]]), ([{"a":"b","b":"c","x":None},["b","a","x","a"]],[["c",1],["c",2],[None,1],["c",2]]),
     ([{"a":"b","b":"a","c":"a","s":"s"},["c","s","a"]],[[None,-1],[None,-1],[None,-1]]),
     ([{"":"z"},[""]],[["z",1]])],
    [("cur in mapping and cur not in seen","cur and cur in mapping and cur not in seen"), ("[None,-1]","[None,len(seen)]"), ("[cur,len(seen)]","[cur,len(seen) if cur is not None else 0]")])
def alias_resolution(p):
    mapping,queries=p
    out=[]
    for cur in queries:
        seen=set()
        while cur in mapping and cur not in seen:
            seen.add(cur)
            cur=mapping[cur]
        out.append([None,-1] if cur in seen else [cur,len(seen)])
    return out


@domain("path-routing",
    "Match slash-separated path components, dropping empty components at both ends and internally. Choose the longest component-prefix; later rule wins ties. Root matches everything. Preserve case. Return target (possibly false or empty) or null per query.",
    [([[],[]],[]), ([[["/","root"]],["/x"]],["root"]),
     ([[["","R"],["//a/","X"],["a","Y"],["a/b","Z"]],["a","a///b/c","aa","A"]],["Y","Z","R","R"]),
     ([[["api/x",0],["api/xy",1]],["api/xz","api/x/"]],[None,0])],
    [("len(key)>=length","len(key)>length"), ("parts[:len(key)]==key","'/'.join(parts).startswith('/'.join(key))"), ("s.split('/')","s.lower().split('/')")])
def path_routing(p):
    rules,queries=p
    def segments(s):
        return [c for c in s.split('/') if c]
    out=[]
    for query in queries:
        parts=segments(query)
        length,best=-1,None
        for path,target in rules:
            key=segments(path)
            if len(key)>=length and parts[:len(key)]==key:
                length,best=len(key),target
        out.append(best)
    return out


@domain("integer-allocation",
    "Allocate n slots among [name,weight] using integer largest remainders. Floor each exact share, assign leftovers by descending remainder then ascending name. Nonnegative weights, unique names, all-zero total gives all zeros. Emit name-sorted rows. Never use floating point.",
    [([0,[]],[]), ([3,[["z",0]]],[["z",0]]), ([2,[["c",1],["a",1],["b",1]]],[["a",1],["b",1],["c",0]]),
     ([4,[["b",3],["a",2],["c",0]]],[["a",2],["b",2],["c",0]]),
     ([1,[["a",9007199254740992],["z",9007199254740993]]],[["a",0],["z",1]])],
    [("-(n*w%total)", "(n*w%total)"), ("sorted(rem)[:extra]", "sorted(rem,reverse=True)[:extra]"), ("[:extra]","[:0]")])
def integer_allocation(p):
    n,rows=p
    total=sum(w for _,w in rows)
    result={k:0 for k,_ in rows}
    if total:
        rem=[]
        for k,w in rows:
            result[k]=n*w//total
            rem.append((-(n*w%total),k))
        extra=n-sum(result.values())
        for _,k in sorted(rem)[:extra]:
            result[k]+=1
    return [[k,result[k]] for k in sorted(result)]


@domain("weighted-cache",
    "Rows [key,size] put/replace MRU; [key,null] reads and promotes only on hit. Positive sizes; evict LRU until total fits. Oversize put is ignored, including when replacing an existing key. Return [read_hit_bools, LRU_to_MRU keys].",
    [([2,[]],[[],[]]), ([1,[["x",1],["x",None]]],[[True],["x"]]),
     ([3,[["a",1],["b",1],["a",None],["c",2],["b",None]]],[[True,False],["a","c"]]),
     ([2,[["a",1],["b",1],["a",3],["a",None]]],[[True],["b","a"]]),
     ([3,[["a",1],["b",1],["a",2],["c",1]]],[[],["a","c"]])],
    [("cache[k]=cache.pop(k)","pass"), ("elif size<=capacity:","elif True:"), ("del cache[next(iter(cache))]","cache.popitem()")])
def weighted_cache(p):
    capacity,events=p
    cache,hits={},[]
    for k,size in events:
        if size is None:
            hits.append(k in cache)
            if k in cache:
                cache[k]=cache.pop(k)
        elif size<=capacity:
            cache.pop(k,None)
            cache[k]=size
            while sum(cache.values())>capacity:
                del cache[next(iter(cache))]
    return [hits,list(cache)]


@domain("savepoint-stack",
    "Process [op,arg] on a key/value map. put takes [k,v]; mark saves a named snapshot. undo restores the newest matching snapshot, discarding it and newer marks; release discards those marks without restoring. Unknown marks do nothing. Return [map,surviving mark names oldest first].",
    [([],[{},[]]), ([["put",["a",1]]],[{"a":1},[]]),
     ([["mark","m"],["put",["x",1]],["mark","m"],["put",["x",2]],["undo","m"]],[{"x":1},["m"]]),
     ([["mark","a"],["put",["k",0]],["mark","b"],["release","a"],["undo","b"]],[{"k":0},[]]),
     ([["mark","a"],["put",["b",False]],["undo","unknown"],["undo","a"]],[{},[]])],
    [("value.copy()", "value"), ("matches[-1]", "matches[0]"), ("if op=='undo':", "if op in ('undo','release'):")])
def savepoint_stack(p):
    value,stack={},[]
    for op,arg in p:
        if op=='put':
            k,v=arg
            value[k]=v
        elif op=='mark':
            stack.append((arg,value.copy()))
        else:
            matches=[i for i,(name,_) in enumerate(stack) if name==arg]
            if matches:
                i=matches[-1]
                if op=='undo':
                    value=stack[i][1]
                del stack[i:]
    return [value,[name for name,_ in stack]]


@domain("dedup-sessions",
    "Events [user,time,id] use the first occurrence of each ID globally, before sorting. For each user sort timestamps and split only when the gap exceeds threshold. Emit sorted [user,start,end,count] sessions. Equal timestamps count individually.",
    [([1,[]],[]), ([0,[["a",2,"1"]]], [["a",2,2,1]]),
     ([2,[["b",8,"d"],["a",1,"d"],["a",3,"y"],["a",1,"x"],["a",6,"z"]]], [["a",1,3,2],["a",6,6,1],["b",8,8,1]]),
     ([0,[["x",1,"a"],["x",1,"b"],["x",2,"c"]]], [["x",1,1,2],["x",2,2,1]])],
    [("if ident not in seen:", "if True:"), ("t-out[-1][2]>gap","t-out[-1][2]>=gap"), ("sorted(times[k])","times[k]")])
def dedup_sessions(p):
    gap,events=p
    times,seen={},set()
    for k,t,ident in events:
        if ident not in seen:
            times.setdefault(k,[]).append(t)
            seen.add(ident)
    out=[]
    for k in sorted(times):
        for t in sorted(times[k]):
            if not out or out[-1][0]!=k or t-out[-1][2]>gap:
                out.append([k,t,t,1])
            else:
                out[-1][2]=t
                out[-1][3]+=1
    return out


@domain("rle-window",
    "Slice a run-length stream [value,count] at nonnegative offset for at most size items. Return normalized runs, merging equal neighbors even across zero-length runs. Counts may reach 10^30; avoid expanding runs.",
    [([[],0,3],[]), ([[["a",2]],1,1],[["a",1]]),
     ([[["x",10**30],["y",1]],10**30-1,4],[["x",1],["y",1]]),
     ([[[None,3],[1,0],[None,2],["z",3]],1,6],[[None,4],["z",2]]),
     ([[["a",1]],1,1],[])],
    [("min(size,count-toss)","count-toss"), ("out[-1][0]==v","False"), ("offset-=toss","offset-=0")])
def rle_window(p):
    runs,offset,size=p
    out=[]
    for v,count in runs:
        toss=min(offset,count)
        offset-=toss
        n=min(size,count-toss)
        if n:
            if out and out[-1][0]==v:
                out[-1][1]+=n
            else:
                out.append([v,n])
            size-=n
        if size==0:
            break
    return out


@domain("shard-reconciliation",
    "Input is an ordered list of shards containing [key,revision,value]. For every key use highest revision, tie goes to earlier shard then later row within that shard. Null is a tombstone. Return sorted [key,value,winning shard index] for live keys.",
    [([],[]), ([[["b",1,0]]],[["b",0,0]]),
     ([[["k",3,1],["k",3,2]],[["k",3,9],["a",2,False]]],[["a",False,1],["k",2,0]]),
     ([[["z",5,None]],[["z",4,"old"],["a",1,1]],[["a",2,None]]],[])],
    [("rev,-shard,pos","rev,shard,pos"), ("rev,-shard,pos","rev,-shard,-pos"), ("if v is not None","if v")])
def shard_reconciliation(p):
    latest={}
    for shard,rows in enumerate(p):
        for pos,(k,rev,v) in enumerate(rows):
            rank=(rev,-shard,pos)
            if k not in latest or rank>latest[k][0]:
                latest[k]=(rank,v,shard)
    return [[k,v,i] for k,(_,v,i) in sorted(latest.items()) if v is not None]


@domain("batch-packing",
    "Pack ordered [id,weight] items greedily in contiguous batches bounded by total weight and maximum count. Zero-weight items still consume count. Oversize items close the current batch and are recorded as rejected (never silently packed). Return [batches,rejected]. Positive count limit.",
    [([2,2,[]],[[],[]]), ([2,1,[['a',2]]],[[['a']],[]]),
     ([2,2,[['a',0],['b',0],['c',1],['x',3],['d',1]]],[[['a','b'],['c'],['d']],['x']]),
     ([3,9,[['a',2],['b',1],['c',1],['x',4]]],[[['a','b'],['c']],['x']])],
    [("len(cur)==count", "False"), ("used+w>limit", "used+w>=limit"), ("if w>limit:", "if False:")])
def batch_packing(p):
    limit,count,items=p
    batches,rejected,cur=[],[],[]
    used=0
    for ident,w in items:
        if cur and (len(cur)==count or used+w>limit):
            batches.append(cur)
            cur,used=[],0
        if w>limit:
            rejected.append(ident)
            continue
        cur.append(ident)
        used+=w
    if cur:
        batches.append(cur)
    return [batches,rejected]
