// step2stl <in.step> <out.stl>: turns a STEP file into one binary STL, in millimetres.
//
// Orca's CLI can't read STEP (only its GUI can), so the slicer worker runs this first. Like Orca's
// GUI it keeps everything in the file as one object, and meshes about as finely. It uses Open CASCADE
// (LGPL-2.1 with exception), linked dynamically. Built by slicer-worker/docker/build-step.sh.
//
// Exit status: 0 done, 2 the file can't be used (why is on the last line of stderr), else broken.

#include <algorithm>
#include <array>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <iostream>
#include <vector>

#include <BRepBndLib.hxx>
#include <BRepMesh_IncrementalMesh.hxx>
#include <BRep_Tool.hxx>
#include <Bnd_Box.hxx>
#include <Message.hxx>
#include <Message_Messenger.hxx>
#include <Poly_Triangulation.hxx>
#include <STEPControl_Reader.hxx>
#include <Standard_Failure.hxx>
#include <TopExp_Explorer.hxx>
#include <TopLoc_Location.hxx>
#include <TopoDS.hxx>
#include <TopoDS_Face.hxx>
#include <gp_Trsf.hxx>

static_assert(sizeof(float) == 4);

// How far the mesh may be from the real surface: Orca's 0.003 mm, coarser for big models.
constexpr double DEFLECTION = 0.003;
constexpr double DEFLECTION_OF_SIZE = 2e-5;
constexpr double ANGLE = 0.5;
// The worker takes no bigger model.
constexpr std::size_t MAX_TRIANGLES = 20'000'000;

static int refuse(const char *why) {
    std::cerr << why << std::endl;
    return 2;
}

static int run(const char *in, const char *out) {
    // Open CASCADE chats on stdout.
    Message::DefaultMessenger()->ChangePrinters().Clear();

    STEPControl_Reader reader;
    if (reader.ReadFile(in) != IFSelect_RetDone)
        return refuse("this isn't a readable STEP file");
    reader.TransferRoots();
    const TopoDS_Shape shape = reader.OneShape();
    if (shape.IsNull() || !TopExp_Explorer(shape, TopAbs_FACE).More())
        return refuse("there's no solid or surface in this STEP file");

    Bnd_Box box;
    BRepBndLib::Add(shape, box);
    if (box.IsVoid() || box.IsOpen())
        return refuse("the STEP file's model has no size");
    const double size = std::sqrt(box.SquareExtent());
    BRepMesh_IncrementalMesh mesh(shape, std::max(DEFLECTION, size * DEFLECTION_OF_SIZE), false, ANGLE, true);

    std::vector<std::array<float, 9>> triangles;
    std::size_t missing = 0;
    for (TopExp_Explorer e(shape, TopAbs_FACE); e.More(); e.Next()) {
        const TopoDS_Face &face = TopoDS::Face(e.Current());
        TopLoc_Location at;
        const Handle(Poly_Triangulation) t = BRep_Tool::Triangulation(face, at);
        if (t.IsNull()) {
            ++missing;
            continue;
        }
        const gp_Trsf move = at.Transformation();
        // A mirrored placement turns the winding round too.
        const bool flip = (face.Orientation() == TopAbs_REVERSED) != move.IsNegative();
        for (int i = 1; i <= t->NbTriangles(); ++i) {
            int n[3];
            t->Triangle(i).Get(n[0], n[1], n[2]);
            if (flip)
                std::swap(n[1], n[2]);
            std::array<float, 9> v;
            for (int k = 0; k < 3; ++k) {
                const gp_Pnt p = t->Node(n[k]).Transformed(move);
                v[3 * k] = float(p.X());
                v[3 * k + 1] = float(p.Y());
                v[3 * k + 2] = float(p.Z());
            }
            if (!std::all_of(v.begin(), v.end(), [](float c) { return std::isfinite(c); }))
                continue;
            triangles.push_back(v);
        }
        if (triangles.size() > MAX_TRIANGLES)
            return refuse("the STEP file's model is too detailed (more than 20 million triangles)");
    }
    if (triangles.empty())
        return refuse("no surface in this STEP file can be meshed");
    if (missing)
        std::cerr << missing << " faces couldn't be meshed and are missing" << std::endl;

    std::FILE *f = std::fopen(out, "wb");
    if (!f) {
        std::perror("can't write the STL");
        return 1;
    }
    char head[80] = "from STEP";
    const std::uint32_t count = std::uint32_t(triangles.size());
    bool ok = std::fwrite(head, 80, 1, f) == 1 && std::fwrite(&count, 4, 1, f) == 1;
    // The normal may be zero: readers work it out from the corners.
    char record[50] = {};
    for (const auto &v : triangles) {
        std::memcpy(record + 12, v.data(), 36);
        ok = ok && std::fwrite(record, sizeof record, 1, f) == 1;
    }
    ok = std::fclose(f) == 0 && ok;
    if (!ok) {
        std::cerr << "can't write the STL" << std::endl;
        return 1;
    }
    return 0;
}

int main(int argc, char **argv) {
    if (argc != 3) {
        std::cerr << "usage: step2stl <in.step> <out.stl>" << std::endl;
        return 64;
    }
    try {
        return run(argv[1], argv[2]);
    } catch (const Standard_Failure &e) {
        std::cerr << e.DynamicType()->Name() << ": " << e.GetMessageString() << std::endl;
        return refuse("this STEP file's geometry is broken");
    } catch (const std::exception &e) {
        std::cerr << e.what() << std::endl;
        return 1;
    }
}
