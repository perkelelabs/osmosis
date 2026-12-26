"""Runs in the virtual machine of `run.sh`. Computer `a` is on a disk that loses what was not synced when the machine
is killed. Computer `b` is on a disk that loses nothing: it must never go back to an older state."""
import os,subprocess as sp,random,time,sys,threading
def sh(c): return sp.run(c,shell=True,capture_output=True,text=True)
def say(*a):
    os.write(con,(" ".join(map(str,a))+"\n").encode())
con=os.open("/dev/ttyS0",os.O_WRONLY)
cmd=dict(x.split("=",1) for x in open("/proc/cmdline").read().split() if "=" in x)
seed=int(cmd["seed"]); phase=cmd["phase"]; random.seed(seed)
A,B="/disk/a","/b"; env={**os.environ,"HOME":A,"PATH":"/usr/bin:/bin:/sbin:/usr/sbin","XDG_RUNTIME_DIR":"","GIT_CONFIG_COUNT":"4","GIT_CONFIG_KEY_3":"core.fsync","GIT_CONFIG_VALUE_3":cmd.get("fsync","committed,loose-object"),"GIT_CONFIG_KEY_0":"user.name","GIT_CONFIG_VALUE_0":"t","GIT_CONFIG_KEY_1":"user.email","GIT_CONFIG_VALUE_1":"t@t","GIT_CONFIG_KEY_2":"safe.directory","GIT_CONFIG_VALUE_2":"*"}
SY=["osmosis","sync"]; END=["--","env",f"HOME={B}"]
def why(s):
    a,b=lines(f"{A}/{T}/{s}.jsonl"),lines(f"{B}/{T}/{s}.jsonl"); n=next((i for i in range(min(len(a),len(b))) if a[i]!=b[i]),min(len(a),len(b))); return f"first difference {n}: a={a[n:n+12]!r} b={b[n:n+12]!r}"
def git(d,*a): return sp.run(["git","-C",d,*a],env=env,capture_output=True,text=True)
def full():
    r=sp.run(SY+END,env=env,capture_output=True,text=True,timeout=60); return r.returncode,(r.stdout+r.stderr).strip()
P="dev/p"; T=".claude/projects/k"
def val(p):
    try: s=open(p).read(); return int(s.split()[0]) if s.strip() else -1
    except FileNotFoundError: return -2
    except Exception as e: return -3
def lines(p):
    try: return open(p,errors="replace").read()
    except FileNotFoundError: return ""
if phase=="init":
    for h in (A,B): os.makedirs(f"{h}/dev",exist_ok=True); os.makedirs(f"{h}/{T}",exist_ok=True)
    os.makedirs(f"{A}/{P}"); git(f"{A}/{P}","init","-q","-b","main")
    for s in "ab":
        for i in range(4): open(f"{A}/{P}/{s}{i}","w").write("0\n")
    git(f"{A}/{P}","add","-A"); git(f"{A}/{P}","commit","-qm","0"); full(); r=full(); os.sync(); say("INIT",r)
if phase=="work":
    p=sp.Popen(SY+["--watch"]+END,env=env,stdout=sp.DEVNULL,stderr=sp.DEVNULL); time.sleep(1.5); say("GO")
    def w(h,s):
        r=random.Random(seed*2+(s=="b")); n={i:max(0,val(f"{h}/{P}/{s}{i}")) for i in range(4)}
        while True:
            i=r.randrange(4); n[i]+=1; f=f"{h}/{P}/{s}{i}"; t=f"{n[i]}\n"+"x"*r.randrange(9000)
            open(f+"~~","w").write(t); os.rename(f+"~~",f)
            if r.random()<.5: open(f"{h}/{T}/{s}.jsonl","a").write(f"{s}{n[i]} "+"y"*r.randrange(3000)+"\n")
            if s=="a" and r.random()<.12: git(f"{h}/{P}","add","-A"); git(f"{h}/{P}","commit","-qm",str(n[i]))
            time.sleep(r.random()*.5)
    threading.Thread(target=w,args=(A,"a"),daemon=True).start(); threading.Thread(target=w,args=(B,"b"),daemon=True).start(); time.sleep(600)
if phase=="check":
    was={f"{s}{i}":val(f"{B}/{P}/{s}{i}") for s in "ab" for i in range(4)}; aw={f"{s}{i}":val(f"{A}/{P}/{s}{i}") for s in "ab" for i in range(4)}
    tb={s:lines(f"{B}/{T}/{s}.jsonl") for s in "ab"}; ta={s:lines(f"{A}/{T}/{s}.jsonl") for s in "ab"}
    pre={s:why(s) for s in "ab"}
    hb=git(f"{B}/{P}","rev-parse","HEAD").stdout.strip(); bad=[]
    for _ in range(4):
        try: r=full()
        except Exception as e: r=(9,str(e))
        if r==(0,""): break
        time.sleep(1)
    for k in was:
        a,b=val(f"{A}/{P}/{k}"),val(f"{B}/{P}/{k}")
        if b<was[k]: bad.append(f"file {k}: b had {was[k]}, a woke with {aw[k]}, now a={a} b={b}")
        elif a!=b: bad.append(f"differ {k} a={a} b={b}")
    for s in "ab":
        a,b=lines(f"{A}/{T}/{s}.jsonl"),lines(f"{B}/{T}/{s}.jsonl")
        if not b.startswith(tb[s]): bad.append(f"talk {s}: b had {len(tb[s])}, a woke with {len(ta[s])}, now a={len(a)} b={len(b)}; before: {pre[s]}")
        elif a!=b: bad.append(f"talk {s} differs a={len(a)} b={len(b)}")
    if git(f"{B}/{P}","merge-base","--is-ancestor",hb,"HEAD").returncode: bad.append("commit went back")
    lost=sum(aw[k]<was[k] for k in was if k[0]=="a"); shorter=len(ta["a"])<len(tb["a"])
    say("RESULT","BAD" if bad or r!=(0,"") else "ok",f"woke_older={lost} talk_shorter={shorter}",repr(r)[:300] if r!=(0,"") else ""," | ".join(bad)); 
os.sync(); say("DONE"); os.system("echo o > /proc/sysrq-trigger"); time.sleep(9)
