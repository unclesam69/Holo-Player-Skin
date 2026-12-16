"""Create the two model files locally from the original PMX and six textures."""
from prepare import *
import zlib
check(reference,'819d1c7257f85181f1fd65b56dd5b0d96b13fe7d16a342a1d10db0a955af8b6f','vertex layout')
patch=zlib.decompress(Path(__file__).with_name('rider.delta').read_bytes())
header_size=28+st.unpack_from('<I',patch,12)[0]
header=patch[:header_size]
changes=patch[header_size:]
mesh=bytes(x^y for x,y in zip(reference,changes))+changes[len(reference):]
model=header+mesh+png.getvalue()
model+=b'\0'*(-len(model)%4)
check(model,'d56bea498cbc7ec892c867fe21b091583361c64eeefe652a1254d9a9d2bdafb6','converted mesh or PNG encoder')
out=Path(sys.argv[2])
out.mkdir(parents=True,exist_ok=True)
(out/'Holo.glb').write_bytes(model)
(out/'Holo.tex').write_bytes(texture)
print("Model and textures verified.")
