from pathlib import Path
import sys,hashlib
base=Path(sys.argv[1]).resolve().parent
def digest(data):
    return hashlib.sha256(data).hexdigest()
def check(data,expected,label):
    if digest(data)!=expected.lower():
        raise SystemExit("Unexpected "+label+". Select the original PantsVer PMX with its matching tex folder.")
check(Path(sys.argv[1]).read_bytes(),'949A642BEE4ECEC71393CA90BD1B2180DE41DDC8D7EF33FE72C0F13D1B0B3497','model')
from pathlib import Path
import struct as st,numpy as np
from PIL import Image
f=Path(sys.argv[1]).open('rb')
def get(fmt):
    return st.unpack('<'+fmt,f.read(st.calcsize('<'+fmt)))
def val(fmt='i'): return get(fmt)[0]
assert f.read(4)==b'PMX '
ver=val('f'); assert val('B')==8
enc,extra,v,t,m,b,mo,rb=get('8B')
def idx(n):return {1:'b',2:'h',4:'i'}[n]
def txt():return f.read(val()).decode('utf-8' if enc else 'utf-16-le')
info=[txt() for _ in range(4)]
V=[];N=[];UV=[];J=[];W=[]
for i in range(val()):
    V.append(get('3f')); N.append(get('3f')); UV.append(get('2f'));f.read(16*extra)
    k=val('B'); n=[1,2,4,2,4][k]
    js=get(idx(b)*n);ws=([1.] if n==1 else list(get('4f')) if n==4 else [val('f')])
    if n==2:ws.append(1-ws[0])
    if k==3:f.read(36)
    J.append([*js,*[0]*(4-n)]); W.append(ws+[0]*(4-n)); f.read(4)
V,N,UV,J,W=map(np.array,(V,N,UV,J,W))
F=np.frombuffer(f.read(val()*v),dtype='<u'+str(v)).reshape(-1,3)
tex=[txt() for i in range(val())]; mats=[]; start=0
for i in range(val()):
    name,en=txt(),txt(); diff=get('4f');f.read(28); flags=val('B');f.read(20)
    tid=val(idx(t));f.read(t+1);f.read(1 if val('B') else t)
    memo=txt();count=val()//3; mats.append((name,tid,diff,flags,F[start:start+count])); start+=count
bones=[]
for i in range(val()):
    name,en=txt(),txt(); pos=get('3f'); par=val(idx(b));f.read(4); flags=val('H')
    f.read(b if flags&1 else 12)
    if flags&768:f.read(b+4)
    if flags&1024:f.read(12)
    if flags&2048:f.read(24)
    if flags&8192:f.read(4)
    if flags&32:
        f.read(b+8)
        for _ in range(val()):
            f.read(b)
            if val('B'):f.read(24)
    bones.append((name,en,np.array(pos),par))
if __name__=='__main__':
    print(info,ver,len(V),len(F),V.min(0),V.max(0))
    for i,file in enumerate(tex):
        im=Image.open(base/file);print(i,file,im.size,im.mode,im.getextrema()[-1])
    for i,(name,tid,diff,flags,faces) in enumerate(mats):
        u=UV[faces.ravel()];print(i,name,tid,np.round(diff,2),flags,len(faces),u.min(0).round(3),u.max(0).round(3))
    for i,(name,en,pos,par) in enumerate(bones):
        n=np.sum((J==i)&(W>0))
        if n or i<15:print(i,name,en,par,pos.round(2),n)

