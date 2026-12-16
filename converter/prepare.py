from pmx import *
import io,json
# A single material for the in-game ped diffuse map.
dim=2048
atlas=Image.new('RGB',(dim,dim),(255,255,255))
slots={5:(0,0,1024),12:(1024,0,1024),9:(0,1024,1024),0:(1024,1024,512),4:(1536,1024,512),3:(1024,1536,256)}
for k,(x,y,size) in slots.items():
    tile=Image.open(base/tex[k]).convert('RGB').resize((size-16,)*2,Image.Resampling.LANCZOS)
    atlas.paste(Image.fromarray(np.pad(np.array(tile),((8,8),(8,8),(0,0)),mode='edge')),(x,y))
atlas.paste((24,13,18),(1280,1536,1536,1792))
ids=[];faces=[];coords=[]
for i,(name,tid,diff,flags,face) in enumerate(mats):
    if diff[3]==0:continue
    used,inv=np.unique(face.flatten(),return_inverse=True)
    # Reverse the winding when reflecting the source Z axis.
    faces.extend(inv.reshape(-1,3)[:,:]+len(ids))
    ids.extend(used)
    if diff[0]==0 or tid<0:
        uv=np.tile([1408 if diff[0]==0 else 1664,1664],(len(used),1))
    else:
        x,y,s=slots[tid]
        uv=UV[used].clip(0,1)*(s-17)+[x+8.5,y+8.5]
    coords.extend(uv/dim)
faces=np.array(faces);coords=np.array(coords)
flip=np.array([-1,1,-1])
def world(p):return (p-[0.016,V[ids,1].min(),0.08])*flip*0.108
pos=world(V[ids]); norm=N[ids]*flip
names={3:'Hips',4:'Spine',5:'Spine1',6:'Chest',7:'Neck',8:'Head',79:'L_Eye',80:'R_Eye',119:'R_WolfEar',120:'L_WolfEar',121:'PendantBase',122:'Pendant'}
for side,off,leg in [('L',0,140),('R',32,136)]:
    for j,n in zip([9+off,10+off,15+off,20+off,leg,leg+1,leg+2,leg+3],['Clavicle','UpperArm','Forearm','Hand','Thigh','Calf','Foot','Toe']):
        names[j]=side+'_'+n
for j in range(87,92):names[j]='Tail_'+str(j-86)
for j in range(92,119):names[j]='Hair_'+str(j-91)
weights=W[ids].copy();joints=J[ids].copy()

# Collapse accessory bones onto the same parent the game actually animates.
keep=[3,4,5,6,8,9,10,15,20,41,42,47,52,136,137,138,139,140,141,142,143]
names[5]='Spine2';names[6]='Spine3'
body=keep.copy()
digits=[]
for side,off in [('L',0),('R',32)]:
    for digit in range(5):
        for k in range(3):
            j=21+off+4*digit+k
            digits.append(j)
            names[j]=f'SKEL_{side}_Finger{digit}{k+(digit!=0)}'
keep+=digits
active=set(keep)
def driver(j):
    if j==7: return 6
    while j not in active:
        if j<3:return 3
        j=bones[j][3]
    return j
for i in np.unique(joints):joints[joints==i]=driver(i)
order=body+digits;lookup={j:i for i,j in enumerate(order)}
jw=np.zeros_like(joints);ww=np.zeros_like(weights)
for i,(row,w) in enumerate(zip(joints,weights)):
    d={}
    for j,t in zip(row,w):
        if t>0:d[lookup[j]]=d.get(lookup[j],0)+t
    for a,(k,r) in enumerate(sorted(d.items(),key=lambda e:-e[1])):
        jw[i,a]=k;ww[i,a]=r/sum(d.values())
# Reference vertex channels in PMX order, without any embedded image data.
def channel(data,kind):
    return np.asarray(data,dtype=kind).tobytes()
reference=b''.join([channel(pos,'<f4'),channel(norm,'<f4'),channel(coords,'<f4'),channel(jw,'<u2'),channel(ww,'<f4'),channel(faces,'<u2')])
texture=st.pack('<II',dim,dim)+atlas.convert('RGBA').tobytes()
check(texture,'e6fbbcfd3719f4244821d422f6d325121845dc555fc860a243f83778174aad87','texture atlas')
png=io.BytesIO()
atlas.save(png,'PNG')
