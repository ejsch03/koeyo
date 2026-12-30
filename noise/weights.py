"""Makes src/weights.bin of DeepFilterNet3's variant without lookahead, as its authors have it:

    curl -LO https://github.com/Rikorose/DeepFilterNet/raw/main/models/DeepFilterNet3_ll_onnx.tar.gz
    tar xzf DeepFilterNet3_ll_onnx.tar.gz
    python weights.py tmp/export src/weights.bin      (needs numpy and onnx)

That has 36 MB of weights, nearly all of them in the matrices of the recurrent layers. Those are
rounded to 5 bits here, in groups of 32 with a scale of their own. Of speech with 16 kinds of noise,
it left as much and as clearly as before. The others have 16 bits.
"""

import sys

import numpy as np
import onnx
from onnx import numpy_helper

GROUP = 32
TOP = 15  # The largest of 5 bits, with a sign.

source, target = sys.argv[1:]
out = bytearray()


def tensors(part):
    """All that a part of the network has, by name, and its recurrent layers in order."""
    graph = onnx.load(f"{source}/{part}.onnx").graph
    found = {i.name: numpy_helper.to_array(i) for i in graph.initializer}
    for node in graph.node:
        if node.op_type == "Constant" and node.attribute[0].name == "value":
            found[node.output[0]] = numpy_helper.to_array(node.attribute[0].t)
    recurrent = [[found[i][0] for i in n.input[1:4]] for n in graph.node if n.op_type == "GRU"]
    # What a convolution, or a layer's bias, is called differs, but not their order.
    convolutions = [
        [found[i] for i in n.input[1:]] for n in graph.node if n.op_type in ("Conv", "ConvTranspose")
    ]
    return found, recurrent, convolutions


def plain(array, shape):
    assert array.size == np.prod(shape), (array.shape, shape)
    halves = array.reshape(shape).astype("<f2")
    assert np.isfinite(halves).all()
    out.extend(halves.tobytes())


def across(array):
    """A convolution's weights by time, frequency and then channel, as they're used."""
    channels, _, times, frequencies = array.shape
    plain(array[:, 0].transpose(1, 2, 0), (times, frequencies, channels))


def mixing(weights, bias):
    """What mixes channels: by what comes in, and then what goes out."""
    plain(weights[:, :, 0, 0].T, weights.shape[1::-1])
    plain(bias, bias.shape)


def separable(first, second):
    across(first[0])
    mixing(*second)


def rounded(matrix):
    groups = matrix.reshape(len(matrix), -1, GROUP)
    # The scale that errs least isn't always the one that has room for the largest.
    best, least = None, None
    for share in (1, 0.9, 0.8, 0.7, 0.6):
        scale = np.abs(groups).max(2) * share / TOP
        codes = np.clip(np.round(groups / np.maximum(scale, 1e-12)[..., None]), -TOP, TOP)
        error = ((codes * scale[..., None] - groups) ** 2).sum(2)
        if best is None:
            best, least = scale, error
        best, least = np.where(error < least, scale, best), np.minimum(error, least)
    rows = best.max(1).astype("<f2")
    shares = np.clip(np.ceil(best / rows[:, None].astype(float) * 255), 1, 255).astype(np.uint8)
    scale = shares / 255 * rows[:, None].astype(float)
    codes = np.clip(np.round(groups / scale[..., None]), -TOP, TOP).astype(int)
    error = ((codes * scale[..., None] - groups) ** 2).sum() / (groups**2).sum()
    print(f"{matrix.shape}: {10 * np.log10(error):.1f} dB of error")
    bits = ((codes.reshape(-1, 1) + 16) >> np.arange(5)) & 1
    out.extend(rows.tobytes() + shares.tobytes() + np.packbits(bits, bitorder="little").tobytes())


found, recurrent, conv = tensors("enc")
across(conv[0][0])
plain(conv[0][1], (64,))
separable(conv[1], conv[2])
separable(conv[3], conv[4])
separable(conv[5], conv[6])
separable(conv[7], conv[8])
separable(conv[9], conv[10])
plain(found["df_fc_emb.0.weight"], (16, 192, 32))
plain(found["emb_gru.linear_in.0.weight"], (16, 32, 32))
plain(found["emb_gru.linear_out.0.weight"], (16, 32, 32))
plain(next(v for k, v in found.items() if v.shape == (512, 1)), (512,))
plain(found["lsnr_fc.0.bias"], (1,))
layers = recurrent

found, recurrent, conv = tensors("erb_dec")
plain(found["emb_gru.linear_in.0.weight"], (16, 32, 32))
plain(found["emb_gru.linear_out.0.weight"], (16, 32, 32))
for beside, first, second in ((0, 1, 2), (3, 4, 5), (6, 7, 8)):
    plain(conv[beside][0], (64,))
    plain(conv[beside][1], (64,))
    separable(conv[first], conv[second])
plain(conv[9][0], (64,))
plain(conv[9][1], (64,))
plain(conv[10][0][0].transpose(1, 2, 0), (2, 3, 64))
plain(conv[10][1], (1,))
layers += recurrent

found, recurrent, conv = tensors("df_dec")
plain(found["df_gru.linear_in.0.weight"], (8, 64, 64))
plain(found["df_skip.weight"], (16, 32, 32))
plain(found["df_out.0.weight"], (16, 32, 60))
plain(conv[0][0][..., 0].transpose(2, 0, 1), (5, 10, 32))
mixing(*conv[1])
layers += recurrent

for _, _, bias in layers:
    plain(bias, (2, 3, 512))
for of_input, of_state, _ in layers:
    rounded(of_input)
    rounded(of_state)

open(target, "wb").write(out)
print(len(out), "bytes")
