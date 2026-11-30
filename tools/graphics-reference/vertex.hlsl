[RootSignature("RootFlags(ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT)")]
float4 main(uint id : SV_VertexID) : SV_Position {
    return float4((id & 1) * 2.0f - 1.0f, (id >> 1) * 2.0f - 1.0f, 0.0f, 1.0f);
}
