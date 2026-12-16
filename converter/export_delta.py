# Build the conversion data from a licensed reference export.
from prepare import *
import zlib
root=Path(__file__).resolve().parent
glb=Path(sys.argv[2]).read_bytes()
n=st.unpack_from('<I',glb,12)[0]
head=glb[:28+n]
meta=json.loads(glb[20:n+20])
offset=meta['bufferViews'][meta['images'][0]['bufferView']]['byteOffset']
mesh=glb[len(head):len(head)+offset]
assert len(mesh)-len(reference)==3266
assert glb[len(head)+offset:].startswith(png.getvalue())
patch=bytes(a^b for a,b in zip(mesh,reference))+mesh[len(reference):]
(root/'rider.delta').write_bytes(zlib.compress(head+patch,9))
print(len(head),len(mesh),len(png.getvalue()),digest(glb),digest(reference))

