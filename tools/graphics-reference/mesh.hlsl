struct V {
    float4 pos : SV_Position;
};

[RootSignature("RootFlags(ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT)")]
[numthreads(1, 1, 1)]
[outputtopology("triangle")]
void main(out vertices V verticesOut[3], out indices uint3 indicesOut[1]) {
    SetMeshOutputCounts(3, 1);
    verticesOut[0].pos = float4(-1, -1, 0, 1);
    verticesOut[1].pos = float4(1, -1, 0, 1);
    verticesOut[2].pos = float4(0, 1, 0, 1);
    indicesOut[0] = uint3(0, 1, 2);
}
