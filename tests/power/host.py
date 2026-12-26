"""Kills virtual machines at any moment, as a power cut: see `run.sh`."""
import subprocess as sp,os,random,time,sys,shutil,signal
bin_,lanes,secs=sys.argv[1],int(sys.argv[2]),float(sys.argv[3]); first=int(sys.argv[4])
FS=sys.argv[5] if len(sys.argv)>5 else "committed,loose-object"
from concurrent.futures import ThreadPoolExecutor
shutil.copy("/osmosis","/r/usr/bin/osmosis"); os.chmod("/r/usr/bin/osmosis",0o755); shutil.copy("/w/guest.py","/r/guest.py"); shutil.copy("/w/init","/r/init"); os.chmod("/r/init",0o755)
sp.run("cd /r && find . | cpio -o -H newc 2>/dev/null | zstd -1 -q > /initrd",shell=True,check=True)
def vm(d,phase,seed,cut=None):
    p=sp.Popen(["qemu-system-x86_64","-enable-kvm","-cpu","host","-m","640","-smp","2","-nographic","-no-reboot","-kernel","/boot/vmlinuz-virt","-initrd","/initrd","-append",f"console=ttyS1 quiet panic=1 phase={phase} seed={seed} fsync={FS}","-serial","stdio","-serial","null","-monitor","none","-drive",f"file={d}/disk,if=virtio,format=raw,cache=writeback","-drive",f"file={d}/bdisk,if=virtio,format=raw,cache=writeback"],stdout=sp.PIPE,stderr=sp.STDOUT,text=True)
    out=""
    if cut:
        for l in p.stdout:
            out+=l
            if l.rstrip().endswith("GO"): break
        time.sleep(cut); p.kill(); p.wait(); return out
    try: out=p.communicate(timeout=100)[0]
    except sp.TimeoutExpired: p.kill(); out="TIMEOUT "+p.communicate()[0]
    return out
def lane(n):
    d=f"/tmp/l{n}"; os.makedirs(d+"/b"); sp.run(f"truncate -s 3G {d}/disk; mkfs.ext4 -q {d}/disk; truncate -s 3G {d}/bdisk; mkfs.ext4 -q {d}/bdisk",shell=True,check=True); r=random.Random(first+n); res=[]; end=time.time()+secs
    o=vm(d,"init",1); 
    if "INIT (0" not in o: return ["init failed "+o[-500:]]
    k=0
    while time.time()<end:
        k+=1; c=r.uniform(1.5,9); vm(d,"work",first*1000+n*100+k,c); time.sleep(3); o=vm(d,"check",1); l=[x[x.index("RESULT"):] for x in o.splitlines() if "RESULT" in x]; res.append(f"cut {c:.1f}s: "+(l[0] if l else "NO RESULT "+o[-400:]))
    return res
with ThreadPoolExecutor(lanes) as e:
    a=[x for l in e.map(lane,range(lanes)) for x in l]
bad=[x for x in a if "RESULT ok" not in x]; print(f"{bin_}: {len(a)} power cuts, {len(bad)} bad, a woke with older files in {sum('woke_older=0' not in x for x in a)}, with a shorter conversation in {sum('talk_shorter=True' in x for x in a)}"); print("\n".join(x[:700] for x in bad[:8]))
