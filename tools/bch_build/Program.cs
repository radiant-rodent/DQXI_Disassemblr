// BchBuild: SPICA-based BCH writer.
//   BchBuild roundtrip <in.bch> <out.bch>     load with SPICA and save again (format test)
using SPICA.Formats.CtrH3D;

System.Globalization.CultureInfo.DefaultThreadCurrentCulture = System.Globalization.CultureInfo.InvariantCulture;
System.Globalization.CultureInfo.CurrentCulture = System.Globalization.CultureInfo.InvariantCulture;

if (args.Length >= 3 && args[0] == "roundtrip")
{
    var h = H3D.Open(File.ReadAllBytes(args[1]));
    Console.WriteLine($"compat {h.BackwardCompatibility}/{h.ForwardCompatibility} conv {h.ConverterVersion} models {h.Models.Count} tex {h.Textures.Count} mats {h.Materials.Count} shaders {h.Shaders.Count} luts {h.LUTs.Count}");
    H3D.Save(args[2], h);
    Console.WriteLine($"{new FileInfo(args[1]).Length} -> {new FileInfo(args[2]).Length}");
    return 0;
}
if (args.Length >= 3 && args[0] == "build") return Build.Run(args[1], args[2]);
if (args.Length >= 4 && args[0] == "retex")
{
    // BchBuild retex <in.bch> <png> <out.bch> [format]: every texture of a texture-only BCH (UI icons) replaced by the PNG, same name
    var h = H3D.Open(File.ReadAllBytes(args[1]));
    var fmt = Enum.Parse<SPICA.PICA.Commands.PICATextureFormat>(args.Length > 4 ? args[4] : "RGBA8");
    var names = h.Textures.Select(t => t.Name).ToList();
    foreach (var n in names)
    {
        var img = SixLabors.ImageSharp.Image.Load<SixLabors.ImageSharp.PixelFormats.Rgba32>(args[2]);
        h.Textures.Remove(h.Textures[n]);
        h.Textures.Add(new SPICA.Formats.CtrH3D.Texture.H3DTexture(n, img, fmt));
    }
    H3D.Save(args[3], h);
    Console.WriteLine($"wrote {args[3]}: {names.Count} textures");
    return 0;
}
if (args.Length >= 2 && args[0] == "clipdump") return Anims.Dump(args[1], args.Length > 2 ? args[2] : null);
if (args.Length >= 4 && args[0] == "anims") return Anims.Run(args[1], args[2], args[3]);
if (args.Length >= 3 && args[0] == "matinfo")
{
    var h = H3D.Open(File.ReadAllBytes(args[1]));
    var m = h.Models[0];
    var mt = m.Materials[args[2]];
    var p = mt.MaterialParams;
    Console.WriteLine($"flags {p.Flags} frag {p.FragmentFlags} texcoordcfg {p.TexCoordConfig} layer {p.RenderLayer} cull {p.FaceCulling} alpha {p.AlphaTest.Enabled}");
    Console.WriteLine($"amb {p.AmbientColor} diff {p.DiffuseColor} emis {p.EmissionColor} spec0 {p.Specular0Color} const0 {p.Constant0Color} const1 {p.Constant1Color} const2 {p.Constant2Color} buf {p.TexEnvBufferColor} colorscale {p.ColorScale}");
    for (int i = 0; i < 6; i++) { var st = p.TexEnvStages[i]; Console.WriteLine($" stage {i} src {st.Source.Color[0]},{st.Source.Color[1]},{st.Source.Color[2]} op {st.Operand.Color[0]} comb {st.Combiner.Color} scale {st.Scale.Color} | a {st.Source.Alpha[0]},{st.Source.Alpha[1]} comb {st.Combiner.Alpha} const {st.Color}"); }
    foreach (var me in m.Meshes.Where(x => x.MaterialIndex == m.Materials.Find(args[2])).Take(1))
    {
        var vs = me.GetVertices();
        foreach (var v in vs.Take(8)) Console.WriteLine($"  v {v.Position} col {v.Color} uv {v.TexCoord0}");
    }
    return 0;
}
if (args.Length >= 2 && args[0] == "bounds")
{
    var h = H3D.Open(File.ReadAllBytes(args[1]));
    foreach (var m in h.Models)
    {
        var lo = new System.Numerics.Vector3(1e9f); var hi = new System.Numerics.Vector3(-1e9f);
        foreach (var me in m.Meshes) foreach (var v in me.GetVertices()) { var p3 = new System.Numerics.Vector3(v.Position.X, v.Position.Y, v.Position.Z); lo = System.Numerics.Vector3.Min(lo, p3); hi = System.Numerics.Vector3.Max(hi, p3); }
        Console.WriteLine($"{m.Name} lo {lo} hi {hi}");
    }
    return 0;
}
if (args.Length >= 2 && args[0] == "lights")
{
    var h = H3D.Open(File.ReadAllBytes(args[1]));
    foreach (var l in h.Lights)
    {
        Console.WriteLine($"light {l.Name} type {l.Type} flags {l.Flags} {l.Content?.GetType().Name}");
        Console.WriteLine("   " + System.Text.Json.JsonSerializer.Serialize(l.Content, new System.Text.Json.JsonSerializerOptions { IncludeFields = true }));
    }
    foreach (var s2 in h.Scenes) Console.WriteLine($"scene {s2.Name}");
    return 0;
}
if (args.Length >= 2 && args[0] == "nodes")
{
    var h = H3D.Open(File.ReadAllBytes(args[1]));
    foreach (var m in h.Models)
    {
        Console.WriteLine($"{m.Name} nodes {m.MeshNodesCount} vis {m.MeshNodesVisibility.Count} cullings {m.SubMeshCullings?.Count} meshes {m.Meshes.Count} visanims {h.VisibilityAnimations.Count}");
        var names = m.MeshNodesTree.Select(x => x).ToList();
        foreach (int i in (args.Length > 2 ? args[2].Split(",").Select(int.Parse) : Enumerable.Range(0, Math.Min(12, m.MeshNodesCount)))) Console.WriteLine($"  node {i} {m.MeshNodesTree.Find(i)} vis {m.MeshNodesVisibility[i]}");
    }
    return 0;
}
if (args.Length >= 3 && args[0] == "boneworld")
{
    // rest-pose world position of every bone, from the inverse bind matrices (what skinning uses) -> JSON
    var h = H3D.Open(File.ReadAllBytes(args[1]));
    var m = h.Models[0];
    var list = new List<object>();
    for (int i = 0; i < m.Skeleton.Count; i++)
    {
        var b = m.Skeleton[i];
        var inv = b.InverseTransform.ToMatrix4x4();
        System.Numerics.Matrix4x4.Invert(inv, out var w);
        list.Add(new { i, name = b.Name, parent = (int)b.ParentIndex, pos = new[] { w.M41, w.M42, w.M43 } });
    }
    File.WriteAllText(args[2], System.Text.Json.JsonSerializer.Serialize(list));
    return 0;
}
if (args.Length >= 2 && args[0] == "clips")
{
    var h = H3D.Open(File.ReadAllBytes(args[1]));
    foreach (var a in h.SkeletalAnimations)
    {
        var els = string.Join(",", a.Elements.Take(6).Select(e => $"{e.Name}:{e.PrimitiveType}"));
        Console.WriteLine($"{a.Name} frames {a.FramesCount} loop {a.AnimationFlags} els {a.Elements.Count} [{els}]");
    }
    return 0;
}
if (args.Length >= 2 && args[0] == "info")
{
    var h = H3D.Open(File.ReadAllBytes(args[1]));
    Console.WriteLine($"compat {h.BackwardCompatibility}/{h.ForwardCompatibility} models {h.Models.Count} tex {h.Textures.Count} mats {h.Materials.Count} anims {h.SkeletalAnimations.Count}");
    foreach (var t in h.Textures) Console.WriteLine($"  tex {t.Name} {t.Width}x{t.Height} {t.Format} mips {t.MipmapSize}");
    foreach (var m in h.Models)
    {
        Console.WriteLine($" model {m.Name} meshes {m.Meshes.Count} mats {m.Materials.Count} bones {m.Skeleton.Count} flags {m.Flags} layer? ");
        for (int i = 0; i < m.Skeleton.Count && args.Length > 2; i++) { var b = m.Skeleton[i]; Console.WriteLine($"   bone {i} {b.Name} parent {b.ParentIndex} t {b.Translation} r {b.Rotation} s {b.Scale} flags {b.Flags}"); }
        foreach (var mt in m.Materials) Console.WriteLine($"   mat {mt.Name} tex0 {mt.Texture0Name} tex1 {mt.Texture1Name} shader {mt.MaterialParams.ShaderReference} lut {mt.MaterialParams.LUTDist0TableName}");
        int mi = 0;
        foreach (var me in m.Meshes)
        {
            var attrs = string.Join(" ", me.Attributes.Select(a => $"{a.Name}:{a.Format}x{a.Elements}*{a.Scale}"));
            var fixedA = string.Join(" ", me.FixedAttributes.Select(a => $"{a.Name}={a.Value}"));
            Console.WriteLine($"   mesh {mi++} mat {me.MaterialIndex} node {me.NodeIndex} layer {me.Layer} prio {me.Priority} skin {me.Skinning} stride {me.VertexStride} verts {me.RawBuffer.Length / Math.Max(1, me.VertexStride)} posoff {me.PositionOffset} subs {me.SubMeshes.Count} [{attrs}] fixed [{fixedA}] bones0 [{string.Join(",", me.SubMeshes[0].BoneIndices.Take(me.SubMeshes[0].BoneIndicesCount))}] subskin {me.SubMeshes[0].Skinning} bools 0x{me.SubMeshes[0].BoolUniforms:X} type {me.Type} prim {me.SubMeshes[0].PrimitiveMode}");
        }
    }
    return 0;
}
Console.Error.WriteLine("usage: BchBuild roundtrip <in> <out>");
return 2;
