// air2spv: translate Roblox's Metal shader pack (AIR bitcode) into Vulkan SPIR-V, once per client version.
//
//   air2spv <shaders_metal_osx.pack> <outdir> [--ll] [--only N]
//
// Each MTLB metallib in the pack becomes <outdir>/<fnv1a64 of the metallib bytes, 16 hex>.spv; the runtime hashes
// the bytes Roblox passes to newLibraryWithData: the same way. --ll also writes the rewritten IR (<hash>.ll).
//
// How: rewrite the AIR entry point into the form LLVM's SPIR-V backend accepts for Vulkan (stage I/O as Input/Output
// globals, resources from llvm.spv.resource.handlefrombinding, air.* calls as LLVM/llvm.spv intrinsics), then run that
// backend in-process. Buffers are accessed as 32-bit words at byte offsets computed with AIR's own data layout, so
// Metal's buffer layout is kept exactly.
//
// Binding map (descriptor set 0, one push-descriptor set): stage base 0 (vertex, compute) or 96 (fragment);
// buffer i -> base+i, texture i -> base+32+i, sampler i -> base+64+i. Stage I/O: user(locnN) -> Location N,
// vertex attribute N -> Location N, render target N -> Location N.
//
// Extra variants for the runtime's motion vectors: vertex shaders that place movable objects get <hash>.m.spv (only the
// position, from this frame's object data and from last frame's) and <hash>.o.spv (the same added to all their outputs,
// for see-through surfaces; see makeMotion); fragment shaders get <hash>.a.spv (only the opacity, see makeCoverage).

#include "llvm/Analysis/VectorUtils.h"
#include "llvm/Analysis/ValueTracking.h"
#include "llvm/Bitcode/BitcodeReader.h"
#include "llvm/IR/Constants.h"
#include "llvm/IR/GetElementPtrTypeIterator.h"
#include "llvm/IR/IRBuilder.h"
#include "llvm/IR/Instructions.h"
#include "llvm/IR/IntrinsicInst.h"
#include "llvm/IR/IntrinsicsSPIRV.h"
#include "llvm/IR/LLVMContext.h"
#include "llvm/IR/LegacyPassManager.h"
#include "llvm/IR/Module.h"
#include "llvm/IR/ReplaceConstant.h"
#include "llvm/IR/Verifier.h"
#include "llvm/MC/TargetRegistry.h"
#include "llvm/Passes/PassBuilder.h"
#include "llvm/Support/CommandLine.h"
#include "llvm/Support/MemoryBuffer.h"
#include "llvm/Support/TargetSelect.h"
#include "llvm/Support/raw_ostream.h"
#include "llvm/Target/TargetMachine.h"
#include "llvm/TargetParser/Triple.h"

#include "spirv-tools/libspirv.hpp"
#include "spirv-tools/optimizer.hpp"

#include <fcntl.h>
#include <sys/wait.h>
#include <unistd.h>

#include <cstdio>
#include <cstring>
#include <fstream>
#include <map>
#include <set>
#include <stdexcept>
#include <string>
#include <vector>

using namespace llvm;

namespace {

[[noreturn]] void fail(const std::string &msg) { throw std::runtime_error(msg); }

enum Stage { Vertex, Fragment, Kernel };

// The number goes up when the output changes, so the runtime (shaders.rs) translates again.
constexpr const char *INDEX = "index-4.txt";

// SPIR-V decoration numbers used in !spirv.Decorations.
constexpr unsigned DecBuiltIn = 11, DecNoPerspective = 13, DecFlat = 14, DecCentroid = 16, DecSample = 17,
                   DecLocation = 30;

struct Tex {
  Value *handle;
  bool storage;  // write access: storage image (no sampler, no LOD queries)
  unsigned dim;  // 1 = 2D, 2 = 3D, 3 = Cube
  bool arrayed, ms;
};

struct Buf {
  Value *handle;
  bool uniform;  // constant address space: [N x <4 x i32>] uniform block; else [0 x i32] storage buffer
};

class Translator {
 public:
  Translator(Module &m) : M(m), C(m.getContext()), DL(m.getDataLayout()), I32(Type::getInt32Ty(C)) {}

  void run() {
    Function *entry = nullptr;
    MDNode *outs = nullptr, *ins = nullptr;
    const char *kinds[] = {"air.vertex", "air.fragment", "air.kernel"};
    for (int s = 0; s < 3; s++)
      if (NamedMDNode *n = M.getNamedMetadata(kinds[s])) {
        if (entry || n->getNumOperands() != 1) fail("expected exactly one entry point");
        MDNode *e = n->getOperand(0);
        entry = cast<Function>(cast<ValueAsMetadata>(e->getOperand(0))->getValue());
        stage = Stage(s);
        outs = cast<MDNode>(e->getOperand(1));  // (fn, outputs, inputs); kernels have no outputs
        ins = cast<MDNode>(e->getOperand(2));
      }
    if (!entry) fail("no entry point");
    base = stage == Fragment ? 96 : 0;

    prepare();
    std::string name = entry->getName().str();
    entry->setName(name + ".air");
    F = Function::Create(FunctionType::get(Type::getVoidTy(C), false), GlobalValue::ExternalLinkage, name, M);
    F->addFnAttr("hlsl.shader", stage == Vertex ? "vertex" : stage == Fragment ? "pixel" : "compute");
    if (stage == Kernel) F->addFnAttr("hlsl.numthreads", "1,1,1");  // runtime patches LocalSize per dispatch size
    BasicBlock *bb = BasicBlock::Create(C, "entry", F);
    IRBuilder<> B(bb);

    for (const MDOperand &op : ins->operands()) argument(B, entry, cast<MDNode>(op));
    std::vector<MDNode *> outVars;
    if (outs)
      for (const MDOperand &op : outs->operands()) outVars.push_back(output(cast<MDNode>(op)));

    BasicBlock *first = &entry->front();
    F->splice(F->end(), entry);
    B.CreateBr(first);
    rewriteReturns(outVars);
    privatizeConstants();
    rewriteCalls();
    for (Argument &arg : entry->args()) {
      for (User *u : make_early_inc_range(arg.users()))
        if (auto *i = dyn_cast<Instruction>(u); i && isa<CastInst>(i) && i->use_empty()) i->eraseFromParent();
      if (!arg.use_empty()) fail("argument still used after translation");
    }
    entry->eraseFromParent();
    for (Function &f : make_early_inc_range(M))
      if (f.isDeclaration() && f.use_empty()) f.eraseFromParent();
    for (NamedMDNode &n : make_early_inc_range(M.named_metadata()))
      if (n.getName().starts_with("air.")) n.eraseFromParent();
  }

  Stage stage = Vertex;
  bool writesDepth = false;
  bool variant = false;            // unused inputs are dropped, buffer notes carry the size
  std::vector<std::string> notes;  // binding summary for the index file

 private:
  Module &M;
  LLVMContext &C;
  const DataLayout DL;  // AIR's layout (Metal's buffer layout); the module's is replaced before codegen
  Type *I32;
  Function *F = nullptr;
  unsigned base = 0;
  std::map<Value *, Tex> texs;
  std::map<Value *, Value *> samplers;

  // ---- metadata helpers ----
 public:
  static std::string str(const MDOperand &op) {
    if (auto *s = dyn_cast_or_null<MDString>(op.get())) return s->getString().str();
    return {};
  }
  static int64_t num(const MDOperand &op) {
    return cast<ConstantInt>(cast<ConstantAsMetadata>(op.get())->getValue())->getSExtValue();
  }
 public:
  static bool has(MDNode *n, const char *key) {
    for (const MDOperand &op : n->operands())
      if (str(op) == key) return true;
    return false;
  }
  static int64_t after(MDNode *n, const char *key, int64_t dflt = -1) {
    for (unsigned i = 0; i + 1 < n->getNumOperands(); i++)
      if (str(n->getOperand(i)) == key) return num(n->getOperand(i + 1));
    return dflt;
  }
 private:
  static std::string afterStr(MDNode *n, const char *key) {
    for (unsigned i = 0; i + 1 < n->getNumOperands(); i++)
      if (str(n->getOperand(i)) == key) return str(n->getOperand(i + 1));
    return {};
  }
  static int userLocation(MDNode *n) {
    for (const MDOperand &op : n->operands()) {
      std::string s = str(op);
      if (s.rfind("user(locn", 0) == 0) return std::stoi(s.substr(9));
    }
    fail("stage variable without user(locnN)");
  }

  // ---- stage I/O ----
  MDNode *decorations(std::vector<std::pair<unsigned, unsigned>> decs) {
    std::vector<Metadata *> list;
    for (auto [d, v] : decs) {
      std::vector<Metadata *> dec{ConstantAsMetadata::get(ConstantInt::get(I32, d))};
      if (d == DecBuiltIn || d == DecLocation) dec.push_back(ConstantAsMetadata::get(ConstantInt::get(I32, v)));
      list.push_back(MDNode::get(C, dec));
    }
    return MDNode::get(C, list);
  }
  GlobalVariable *stageVar(Type *t, bool input, MDNode *decs) {
    auto *g = new GlobalVariable(M, t, false, GlobalValue::ExternalLinkage, nullptr, input ? "in" : "out", nullptr,
                                 GlobalValue::NotThreadLocal, input ? 7 : 8, input);
    g->setVisibility(GlobalValue::HiddenVisibility);
    g->setMetadata("spirv.Decorations", decs);
    return g;
  }
  GlobalVariable *stageVar(Type *t, bool input, std::vector<std::pair<unsigned, unsigned>> decs) {
    return stageVar(t, input, decorations(decs));
  }

  Value *handle(IRBuilder<> &B, Type *t, unsigned binding, const std::string &nm) {
    // Each binding needs its own name global, or the backend merges handles.
    Constant *name = B.CreateGlobalString(nm, "res." + nm);
    return B.CreateIntrinsic(t, Intrinsic::spv_resource_handlefrombinding,
                             {B.getInt32(0), B.getInt32(binding), B.getInt32(1), B.getInt32(0), name});
  }

  void argument(IRBuilder<> &B, Function *entry, MDNode *md) {
    Argument *arg = entry->getArg(num(md->getOperand(0)));
    std::string kind = str(md->getOperand(1));
    Type *t = arg->getType();
    if (variant && arg->use_empty()) return;
    auto builtin = [&](unsigned b) {
      arg->replaceAllUsesWith(B.CreateLoad(t, stageVar(t, true, {{DecBuiltIn, b}})));
    };
    if (kind == "air.vertex_input") {
      arg->replaceAllUsesWith(B.CreateLoad(t, stageVar(t, true, {{DecLocation, (unsigned)after(md, "air.location_index")}})));
    } else if (kind == "air.fragment_input") {
      std::vector<std::pair<unsigned, unsigned>> d{{DecLocation, (unsigned)userLocation(md)}};
      if (has(md, "air.flat") || t->getScalarType()->isIntegerTy()) d.push_back({DecFlat, 0});
      else {
        if (has(md, "air.no_perspective")) d.push_back({DecNoPerspective, 0});
        if (has(md, "air.centroid")) d.push_back({DecCentroid, 0});
        else if (has(md, "air.sample")) d.push_back({DecSample, 0});
      }
      arg->replaceAllUsesWith(B.CreateLoad(t, stageVar(t, true, d)));
    } else if (kind == "air.position") builtin(15);           // FragCoord
    else if (kind == "air.front_facing") builtin(17);         // FrontFacing
    else if (kind == "air.vertex_id") builtin(42);            // VertexIndex (both include the base vertex)
    else if (kind == "air.instance_id") builtin(43);          // InstanceIndex (both include the base instance)
    else if (kind == "air.thread_position_in_grid") builtin(28);         // GlobalInvocationId
    else if (kind == "air.thread_position_in_threadgroup") builtin(27);  // LocalInvocationId
    else if (kind == "air.thread_index_in_threadgroup") builtin(29);     // LocalInvocationIndex
    else if (kind == "air.buffer") buffer(B, arg, md);
    else if (kind == "air.texture") texture(B, arg, md);
    else if (kind == "air.sampler") {
      unsigned i = after(md, "air.location_index");
      samplers[arg] = handle(B, TargetExtType::get(C, "spirv.Sampler"), base + 64 + i, "s" + std::to_string(i));
      notes.push_back("s" + std::to_string(i));
    } else fail("unsupported argument kind " + kind);
  }

  MDNode *output(MDNode *md) {
    std::string kind = str(md->getOperand(0));
    if (kind == "air.vertex_output") return decorations({{DecLocation, (unsigned)userLocation(md)}});
    if (kind == "air.position") return decorations({{DecBuiltIn, 0}});
    if (kind == "starlight.cull") return decorations({{DecBuiltIn, 4}});  // CullDistance (makeMotion)
    if (kind == "air.point_size") return decorations({{DecBuiltIn, 1}});
    if (kind == "air.render_target") return decorations({{DecLocation, (unsigned)num(md->getOperand(1))}});
    if (kind == "air.depth") {
      writesDepth = true;
      return decorations({{DecBuiltIn, 22}});  // FragDepth
    }
    fail("unsupported output kind " + kind);
  }

  void rewriteReturns(std::vector<MDNode *> &outs) {
    std::vector<ReturnInst *> rets;
    for (BasicBlock &bb : *F)
      if (auto *r = dyn_cast<ReturnInst>(bb.getTerminator())) rets.push_back(r);
    std::vector<GlobalVariable *> vars(outs.size(), nullptr);
    for (ReturnInst *r : rets) {
      IRBuilder<> B(r);
      if (Value *v = r->getReturnValue()) {
        auto *st = dyn_cast<StructType>(v->getType());
        unsigned n = st ? st->getNumElements() : 1;
        if (n != outs.size()) fail("return value does not match the output list");
        for (unsigned i = 0; i < n; i++) {
          Type *ft = st ? st->getElementType(i) : v->getType();
          if (!vars[i]) vars[i] = stageVar(ft, false, outs[i]);
          B.CreateStore(st ? B.CreateExtractValue(v, i) : v, vars[i]);
        }
      }
      B.CreateRetVoid();
      r->eraseFromParent();
    }
  }

  // ---- IR clean-ups the backend or the buffer rewrite need ----
  void prepare() {
    std::vector<Instruction *> work;
    for (Function &fn : M)
      for (BasicBlock &bb : fn)
        for (Instruction &i : bb)
          if (isa<ShuffleVectorInst>(i) || isa<MemIntrinsic>(i) || (isa<SelectInst>(i) && i.getType()->isPointerTy()))
            work.push_back(&i);
    for (Instruction *i : work) prepareOne(i);
    work.clear();
    for (Function &fn : M)
      for (BasicBlock &bb : fn)
        for (Instruction &i : bb)
          if (isa<LoadInst>(i) || isa<StoreInst>(i)) work.push_back(&i);
    for (Instruction *i : work) prepareOne(i);
  }

  void prepareOne(Instruction *i) {
    {
      IRBuilder<> B(i);
      if (isa<LoadInst>(i) || isa<StoreInst>(i)) {
        // Metal keeps float3 in 16 bytes, so AIR moves float4 through float3 slots of local memory. The backend
        // spreads the extra lane into the next element: access the slot with its own type instead.
        Value *ptr = getLoadStorePointerOperand(i);
        unsigned as = ptr->getType()->getPointerAddressSpace();
        if (as == 1 || as == 2) return;  // buffers and constant tables are rewritten separately
        Type *slot = slotType(ptr);
        Type *vt = getLoadStoreType(i);
        if (slot && slot != vt && (slot->isArrayTy() || slot->isStructTy())) {
          // An access at the start of an aggregate means its first element: address that element explicitly.
          std::vector<Value *> idx{B.getInt32(0)};
          Type *leaf = slot;
          while (leaf != vt && (leaf->isArrayTy() || leaf->isStructTy())) {
            leaf = leaf->isArrayTy() ? leaf->getArrayElementType() : leaf->getStructElementType(0);
            idx.push_back(B.getInt32(0));
          }
          ptr = B.CreateInBoundsGEP(slot, ptr, idx);
          if (auto *l = dyn_cast<LoadInst>(i)) l->setOperand(0, ptr);
          else cast<StoreInst>(i)->setOperand(1, ptr);
          slot = leaf;
        }
        auto *sv = dyn_cast_or_null<FixedVectorType>(slot);
        auto *vv = dyn_cast<FixedVectorType>(vt);
        if (!sv || !vv || sv == vv || sv->getElementType() != vv->getElementType()) return;
        if (auto *l = dyn_cast<LoadInst>(i)) {
          l->replaceAllUsesWith(loadAs(B, ptr, sv, vv, l->getAlign()));
        } else {
          auto *s = cast<StoreInst>(i);
          SmallVector<int, 4> mask;
          for (unsigned k = 0; k < sv->getNumElements(); k++) mask.push_back(k < vv->getNumElements() ? (int)k : -1);
          B.CreateAlignedStore(B.CreateShuffleVector(s->getValueOperand(), mask), ptr, s->getAlign());
        }
        i->eraseFromParent();
      } else if (auto *sv = dyn_cast<ShuffleVectorInst>(i)) {
        if (!isa<UndefValue>(sv->getOperand(1))) return;
        // Lanes taken from an undef operand: make them poison (the backend reads them from operand 0).
        int n = cast<FixedVectorType>(sv->getOperand(0)->getType())->getNumElements();
        SmallVector<int, 8> mask(sv->getShuffleMask());
        for (int &m : mask)
          if (m >= n) m = -1;
        sv->setShuffleMask(mask);
      } else if (auto *s = dyn_cast<SelectInst>(i)) {
        // select of pointers needs VariablePointers: select the loaded values instead (both addresses are valid).
        for (User *u : make_early_inc_range(s->users())) {
          auto *l = dyn_cast<LoadInst>(u);
          if (!l) fail("pointer select used by a non-load");
          IRBuilder<> LB(l);
          Value *x = LB.CreateAlignedLoad(l->getType(), s->getTrueValue(), l->getAlign());
          Value *y = LB.CreateAlignedLoad(l->getType(), s->getFalseValue(), l->getAlign());
          l->replaceAllUsesWith(LB.CreateSelect(s->getCondition(), x, y));
          l->eraseFromParent();
        }
        s->eraseFromParent();
      } else if (auto *mc = dyn_cast<MemCpyInst>(i)) {
        // Copies between buffers become 32-bit word copies through byte GEPs.
        unsigned as = mc->getDestAddressSpace(), sa = mc->getSourceAddressSpace();
        auto *len = dyn_cast<ConstantInt>(mc->getLength());
        if (as != 1 && as != 2 && sa != 1 && sa != 2) return;
        if (!len || len->getZExtValue() % 4) fail("buffer memcpy of a non-constant or odd size");
        for (uint64_t k = 0; k < len->getZExtValue(); k += 4) {
          Value *src = B.CreateConstGEP1_64(B.getInt8Ty(), mc->getSource(), k);
          Value *dst = B.CreateConstGEP1_64(B.getInt8Ty(), mc->getDest(), k);
          B.CreateStore(B.CreateLoad(I32, src), dst);
        }
        mc->eraseFromParent();
      } else if (auto *ms = dyn_cast<MemSetInst>(i)) {
        // The backend cannot select memset: store a zero value of the destination's type.
        auto *len = dyn_cast<ConstantInt>(ms->getLength());
        auto *val = dyn_cast<ConstantInt>(ms->getValue());
        Value *dst = ms->getDest()->stripPointerCasts();
        Type *ty = isa<AllocaInst>(dst) ? cast<AllocaInst>(dst)->getAllocatedType()
                   : isa<GetElementPtrInst>(dst) ? cast<GetElementPtrInst>(dst)->getResultElementType()
                                                 : nullptr;
        if (!len || !val || !val->isZero() || !ty || DL.getTypeAllocSize(ty) != len->getZExtValue())
          fail("unsupported memset");
        B.CreateStore(Constant::getNullValue(ty), dst);
        ms->eraseFromParent();
      }
    }
  }

  static Type *slotType(Value *p) {
    p = p->stripPointerCasts();
    if (auto *g = dyn_cast<GetElementPtrInst>(p)) return g->getResultElementType();
    if (auto *a = dyn_cast<AllocaInst>(p)) return a->getAllocatedType();
    if (auto *g = dyn_cast<GlobalVariable>(p)) return g->getValueType();
    return nullptr;
  }

  // ---- buffers: 32-bit words at byte offsets computed with AIR's data layout ----
  void buffer(IRBuilder<> &B, Argument *arg, MDNode *md) {
    unsigned i = after(md, "air.location_index");
    bool uniform = arg->getType()->getPointerAddressSpace() == 2;
    int64_t size = after(md, "air.buffer_size", 0);
    if (uniform && (size <= 0 || size > 65536)) uniform = false;  // too big (or unknown) for a uniform block
    Type *elem = uniform ? (Type *)ArrayType::get(FixedVectorType::get(I32, 4), (size + 15) / 16)
                         : (Type *)ArrayType::get(I32, 0);
    bool writable = !uniform && !has(md, "air.read");
    Type *ht = TargetExtType::get(C, "spirv.VulkanBuffer", {elem}, {uniform ? 2u : 12u, writable ? 1u : 0u});
    Buf b{handle(B, ht, base + i, "b" + std::to_string(i)), uniform};
    notes.push_back((uniform ? "u" : writable ? "w" : "r") + std::to_string(i) + (variant ? ":" + std::to_string(size) : ""));
    walk(arg, B.getInt32(0), b);
    for (auto &[phi, op] : offPhis) {
      if (!phi->use_empty()) fail("buffer pointer phi still used");
      phi->eraseFromParent();
    }
    offPhis.clear();
  }
  std::map<PHINode *, PHINode *> offPhis;

  Value *gepOffset(IRBuilder<> &B, GetElementPtrInst *g) {
    Value *off = B.getInt32(0);
    for (gep_type_iterator it = gep_type_begin(g), e = gep_type_end(g); it != e; ++it) {
      Value *idx = it.getOperand();
      if (StructType *st = it.getStructTypeOrNull()) {
        uint64_t fo = DL.getStructLayout(st)->getElementOffset(cast<ConstantInt>(idx)->getZExtValue());
        off = B.CreateAdd(off, B.getInt32(fo));
      } else {
        uint64_t stride = it.getSequentialElementStride(DL);
        off = B.CreateAdd(off, B.CreateMul(B.CreateSExtOrTrunc(idx, I32), B.getInt32(stride)));
      }
    }
    return off;
  }

  void walk(Value *ptr, Value *off, Buf &b) {
    for (User *u : make_early_inc_range(ptr->users())) {
      auto *inst = cast<Instruction>(u);
      IRBuilder<> B(inst);
      if (auto *g = dyn_cast<GetElementPtrInst>(inst)) {
        walk(g, B.CreateAdd(off, gepOffset(B, g)), b);
      } else if (isa<BitCastInst>(inst)) {  // ptr-to-ptr casts left by the bitcode upgrade
        walk(inst, off, b);
      } else if (auto *phi = dyn_cast<PHINode>(inst)) {  // offsets merge where the pointers did
        PHINode *&op = offPhis[phi];
        bool first = !op;
        if (first) {
          op = PHINode::Create(I32, phi->getNumIncomingValues(), "", phi->getIterator());
          for (unsigned k = 0; k < phi->getNumIncomingValues(); k++)
            op->addIncoming(PoisonValue::get(I32), phi->getIncomingBlock(k));
        }
        for (unsigned k = 0; k < phi->getNumIncomingValues(); k++)
          if (phi->getIncomingValue(k) == ptr) {
            op->setIncomingValue(k, off);
            phi->setIncomingValue(k, PoisonValue::get(phi->getType()));
          }
        if (first) walk(phi, op, b);
        continue;  // erased once every incoming pointer is resolved (in buffer())
      } else if (auto *l = dyn_cast<LoadInst>(inst)) {
        l->replaceAllUsesWith(loadWords(B, b, off, l->getType(), l->getAlign().value()));
      } else if (auto *s = dyn_cast<StoreInst>(inst)) {
        if (s->getPointerOperand() != ptr) fail("buffer pointer stored as a value");
        storeWords(B, b, off, s->getValueOperand());
      } else if (auto *c = dyn_cast<CallInst>(inst); c && c->getCalledFunction() &&
                                                       c->getCalledFunction()->getName().starts_with("air.atomic.global.add")) {
        Value *p = wordPtr(B, b, B.CreateLShr(off, 2));
        c->replaceAllUsesWith(B.CreateAtomicRMW(AtomicRMWInst::Add, p, c->getArgOperand(1), MaybeAlign(4),
                                                // Vulkan forbids relaxed order with storage-class semantics, which the backend always sets.
                                                AtomicOrdering::AcquireRelease, C.getOrInsertSyncScopeID("device")));
      } else {
        std::string s;
        raw_string_ostream os(s);
        inst->print(os);
        fail("unsupported buffer use: " + s);
      }
      inst->eraseFromParent();
    }
  }

  Value *wordPtr(IRBuilder<> &B, Buf &b, Value *word) {  // storage buffers only
    return B.CreateIntrinsic(PointerType::get(C, 11), Intrinsic::spv_resource_getpointer, {b.handle, word});
  }
  Value *vec4At(IRBuilder<> &B, Buf &b, Value *vec) {  // uniform buffers only
    Value *p = B.CreateIntrinsic(PointerType::get(C, 12), Intrinsic::spv_resource_getpointer, {b.handle, vec});
    return B.CreateLoad(FixedVectorType::get(I32, 4), p);
  }

  static unsigned words(Type *t) {
    Type *s = t->getScalarType();
    if (s->getPrimitiveSizeInBits() != 32) fail("buffer access of a non-32-bit type");
    if (auto *v = dyn_cast<FixedVectorType>(t)) return v->getNumElements();
    return 1;
  }

  Value *loadWords(IRBuilder<> &B, Buf &b, Value *off, Type *t, uint64_t align) {
    unsigned n = words(t);
    Value *w = B.CreateLShr(off, 2);
    Type *st = t->getScalarType();
    if (b.uniform && n == 4 && align >= 16) return B.CreateBitCast(vec4At(B, b, B.CreateLShr(w, 2)), t);
    Value *out = PoisonValue::get(t);
    for (unsigned k = 0; k < n; k++) {
      Value *wk = B.CreateAdd(w, B.getInt32(k));
      Value *word = b.uniform ? B.CreateExtractElement(vec4At(B, b, B.CreateLShr(wk, 2)), B.CreateAnd(wk, 3))
                              : B.CreateLoad(I32, wordPtr(B, b, wk));
      Value *e = B.CreateBitCast(word, st);
      out = n == 1 ? e : B.CreateInsertElement(out, e, k);
    }
    return out;
  }

  void storeWords(IRBuilder<> &B, Buf &b, Value *off, Value *v) {
    if (b.uniform) fail("store to a constant buffer");
    unsigned n = words(v->getType());
    Value *w = B.CreateLShr(off, 2);
    for (unsigned k = 0; k < n; k++) {
      Value *e = n == 1 ? v : B.CreateExtractElement(v, k);
      B.CreateStore(B.CreateBitCast(e, I32), wordPtr(B, b, B.CreateAdd(w, B.getInt32(k))));
    }
  }

  // ---- textures ----
  void texture(IRBuilder<> &B, Argument *arg, MDNode *md) {
    unsigned i = after(md, "air.location_index");
    std::string tn = afterStr(md, "air.arg_type_name");  // e.g. "texture2d_array<float, sample>"
    Tex t{};
    std::string shape = tn.substr(0, tn.find('<'));
    if (shape == "texture2d") t.dim = 1;
    else if (shape == "texture2d_array") t.dim = 1, t.arrayed = true;
    else if (shape == "texture2d_ms") t.dim = 1, t.ms = true;
    else if (shape == "texture3d") t.dim = 2;
    else if (shape == "texturecube") t.dim = 3;
    else fail("unsupported texture type " + tn);
    t.storage = tn.find("write") != std::string::npos;
    Type *sampled = tn.find("<float") != std::string::npos ? Type::getFloatTy(C) : I32;
    Type *ht = TargetExtType::get(C, "spirv.Image", {sampled},
                                  {t.dim, 0, t.arrayed ? 1u : 0u, t.ms ? 1u : 0u, t.storage ? 2u : 1u, 0});
    t.handle = handle(B, ht, base + 32 + i, "t" + std::to_string(i));
    notes.push_back((t.storage ? "i" : "t") + std::to_string(i));
    texs[arg] = t;
  }

  // ---- constants in the constant address space become Private module variables ----
  void privatizeConstants() {
    for (GlobalVariable &g : make_early_inc_range(M.globals())) {
      if (g.getAddressSpace() != 2 || !g.hasInitializer()) continue;
      auto *n = new GlobalVariable(M, g.getValueType(), true, GlobalValue::InternalLinkage, g.getInitializer(),
                                   g.getName() + ".p", nullptr, GlobalValue::NotThreadLocal, 10);
      convertUsersOfConstantsToInstructions({&g});
      repoint(&g, n, g.getValueType());
      g.eraseFromParent();
    }
  }
  // pointee: the type `old` points at, so loads can be matched to it (AIR loads float4 from padded float3 slots,
  // which the SPIR-V backend cannot legalize).
  void repoint(Value *old, Value *nw, Type *pointee) {
    for (User *u : make_early_inc_range(old->users())) {
      auto *inst = cast<Instruction>(u);
      IRBuilder<> B(inst);
      if (auto *g = dyn_cast<GetElementPtrInst>(inst)) {
        std::vector<Value *> idx(g->idx_begin(), g->idx_end());
        Value *ng = B.CreateGEP(g->getSourceElementType(), nw, idx, "", g->isInBounds());
        repoint(g, ng, g->getResultElementType());
      } else if (isa<BitCastInst>(inst)) {
        repoint(inst, nw, pointee);
      } else if (auto *l = dyn_cast<LoadInst>(inst)) {
        l->replaceAllUsesWith(loadAs(B, nw, pointee, l->getType(), l->getAlign()));
      } else if (auto *c = dyn_cast<CallInst>(inst); c && isa<MemCpyInst>(c) && c->getArgOperand(1) == old) {
        c->setArgOperand(1, nw);
        continue;
      } else {
        fail("unsupported use of a constant table: " + std::string(inst->getOpcodeName()));
      }
      inst->eraseFromParent();
    }
  }
  Value *loadAs(IRBuilder<> &B, Value *p, Type *pointee, Type *want, Align align) {
    if (pointee == want) return B.CreateAlignedLoad(want, p, align);
    auto *pv = dyn_cast<FixedVectorType>(pointee);
    auto *wv = dyn_cast<FixedVectorType>(want);
    if (pv && wv && pv->getElementType() == wv->getElementType()) {
      Value *v = B.CreateAlignedLoad(pv, p, align);
      SmallVector<int, 4> mask;
      for (unsigned k = 0; k < wv->getNumElements(); k++) mask.push_back(k < pv->getNumElements() ? (int)k : -1);
      return B.CreateShuffleVector(v, mask);
    }
    if (pv && pv->getElementType() == want) return B.CreateExtractElement(B.CreateAlignedLoad(pv, p, align), B.getInt32(0));
    fail("load type does not match a constant table element");
  }

  // ---- air.* calls ----
  Tex &tex(Value *v) {
    auto it = texs.find(v->stripPointerCasts());
    if (it == texs.end()) fail("texture operand is not a texture argument");
    return it->second;
  }
  Value *smp(Value *v) {
    auto it = samplers.find(v->stripPointerCasts());
    if (it == samplers.end()) fail("sampler operand is not a sampler argument");
    return it->second;
  }

  Value *call(IRBuilder<> &B, Intrinsic::ID id, ArrayRef<Type *> tys, ArrayRef<Value *> args) {
    Function *f = Intrinsic::getOrInsertDeclaration(&M, id, tys);
    return B.CreateCall(f, args);
  }
  static bool isZero(Value *v) { return isa<Constant>(v) && cast<Constant>(v)->isNullValue(); }

  Value *withLayer(IRBuilder<> &B, Value *coord, Value *layer, bool toFloat) {
    auto *vt = cast<FixedVectorType>(coord->getType());
    Type *st = vt->getElementType();
    Value *out = PoisonValue::get(FixedVectorType::get(st, vt->getNumElements() + 1));
    for (unsigned k = 0; k < vt->getNumElements(); k++) out = B.CreateInsertElement(out, B.CreateExtractElement(coord, k), k);
    return B.CreateInsertElement(out, toFloat ? B.CreateUIToFP(layer, st) : layer, vt->getNumElements());
  }

  // sample: Metal (coord, [layer], bool, offset, bool is_lod, float lod_or_bias)
  Value *sample(IRBuilder<> &B, CallInst *c, Value *coord, Value *offset, Value *isLod, Value *v) {
    Tex &t = tex(c->getArgOperand(0));
    Value *s = smp(c->getArgOperand(1));
    Type *rt = c->getType();
    bool lod = cast<ConstantInt>(isLod)->isOne() || stage != Fragment;
    if (lod) return call(B, Intrinsic::spv_resource_samplelevel, {rt, t.handle->getType(), s->getType(), coord->getType(), offset->getType()},
                         {t.handle, s, coord, v, offset});
    if (isZero(v)) return call(B, Intrinsic::spv_resource_sample, {rt, t.handle->getType(), s->getType(), coord->getType(), offset->getType()},
                               {t.handle, s, coord, offset});
    return call(B, Intrinsic::spv_resource_samplebias, {rt, t.handle->getType(), s->getType(), coord->getType(), offset->getType()},
                {t.handle, s, coord, v, offset});
  }

  Value *dims(IRBuilder<> &B, Tex &t, Value *lod) {  // (w, h[, d|layers][, levels])
    unsigned n = t.dim == 2 || t.arrayed ? 3 : 2;
    if (t.storage) return call(B, n == 3 ? Intrinsic::spv_resource_getdimensions_xyz : Intrinsic::spv_resource_getdimensions_xy,
                               {t.handle->getType()}, {t.handle});
    return call(B, n == 3 ? Intrinsic::spv_resource_getdimensions_levels_xyz : Intrinsic::spv_resource_getdimensions_levels_xy,
                {t.handle->getType()}, {t.handle, lod});
  }

  Value *minmax(IRBuilder<> &B, Intrinsic::ID id, Value *a, Value *b) { return B.CreateBinaryIntrinsic(id, a, b); }

  Value *translate(IRBuilder<> &B, CallInst *c, StringRef name) {
    auto a = [&](unsigned i) { return c->getArgOperand(i); };
    Type *rt = c->getType();
    // strip the type suffix: air.fast_clamp.v3f32 -> fast_clamp; air.read_texture_2d.s.v4i32 -> read_texture_2d.s
    StringRef op = name.drop_front(4);
    if (!op.starts_with("convert.")) {
      size_t dot = op.rfind('.');
      if (dot != StringRef::npos) {
        StringRef suf = op.substr(dot + 1);
        if (suf.starts_with("v") || suf.starts_with("f") || suf.starts_with("i")) op = op.substr(0, dot);
      }
    }
    if (op.consume_front("fast_")) {}

    static const std::map<std::string, Intrinsic::ID> unary = {
        {"fabs", Intrinsic::fabs},   {"sqrt", Intrinsic::sqrt},   {"floor", Intrinsic::floor},
        {"ceil", Intrinsic::ceil},   {"round", Intrinsic::round}, {"rint", Intrinsic::rint},
        {"exp2", Intrinsic::exp2},   {"exp", Intrinsic::exp},     {"log2", Intrinsic::log2},
        {"log", Intrinsic::log},     {"sin", Intrinsic::sin},     {"cos", Intrinsic::cos},
        {"atan", Intrinsic::atan},   {"rsqrt", Intrinsic::spv_rsqrt}, {"fract", Intrinsic::spv_frac},
        {"dfdx", Intrinsic::spv_ddx}, {"dfdy", Intrinsic::spv_ddy}, {"fwidth", Intrinsic::spv_fwidth},
        {"popcount", Intrinsic::ctpop}};
    static const std::map<std::string, Intrinsic::ID> binary = {
        {"fmax", Intrinsic::maxnum}, {"fmin", Intrinsic::minnum}, {"pow", Intrinsic::pow},
        {"atan2", Intrinsic::atan2}, {"max.s", Intrinsic::smax},  {"min.s", Intrinsic::smin},
        {"max.u", Intrinsic::umax},  {"min.u", Intrinsic::umin}};
    std::string key = op.str();
    if (auto it = unary.find(key); it != unary.end()) return call(B, it->second, {rt}, {a(0)});
    if (auto it = binary.find(key); it != binary.end()) return minmax(B, it->second, a(0), a(1));
    if (key == "clamp") return minmax(B, Intrinsic::minnum, minmax(B, Intrinsic::maxnum, a(0), a(1)), a(2));
    if (key == "clamp.s") return minmax(B, Intrinsic::smin, minmax(B, Intrinsic::smax, a(0), a(1)), a(2));
    if (key == "clamp.u") return minmax(B, Intrinsic::umin, minmax(B, Intrinsic::umax, a(0), a(1)), a(2));
    if (key == "fma") return call(B, Intrinsic::fma, {rt}, {a(0), a(1), a(2)});
    if (key == "mix") return call(B, Intrinsic::spv_lerp, {rt}, {a(0), a(1), a(2)});
    if (key == "dot") return call(B, Intrinsic::spv_fdot, {a(0)->getType()}, {a(0), a(1)});
    if (key == "abs.s") return call(B, Intrinsic::abs, {rt}, {a(0), B.getFalse()});
    if (key == "clz") {  // Metal: clz(0) = 32; FindUMsb(0) = -1
      Value *high = call(B, Intrinsic::spv_firstbituhigh, {rt}, {a(0)});
      return B.CreateSelect(B.CreateICmpEQ(a(0), Constant::getNullValue(rt)), ConstantInt::get(rt, 32),
                            B.CreateSub(ConstantInt::get(rt, 31), high));
    }
    if (key == "ctz") {  // Metal: ctz(0) = 32; FindILsb(0) = -1
      Value *low = call(B, Intrinsic::spv_firstbitlow, {rt}, {a(0)});
      return B.CreateSelect(B.CreateICmpEQ(a(0), Constant::getNullValue(rt)), ConstantInt::get(rt, 32), low);
    }
    if (key == "sign") {
      Constant *one = ConstantFP::get(rt, 1.0), *zero = ConstantFP::get(rt, 0.0);
      return B.CreateSelect(B.CreateFCmpOGT(a(0), zero), one,
                            B.CreateSelect(B.CreateFCmpOLT(a(0), zero), ConstantFP::get(rt, -1.0), zero));
    }
    if (key == "any") return call(B, Intrinsic::spv_any, {a(0)->getType()}, {a(0)});
    if (key == "all") return call(B, Intrinsic::spv_all, {a(0)->getType()}, {a(0)});
    if (key == "discard_fragment") return call(B, Intrinsic::spv_discard, {}, {});
    if (key == "wg.barrier") return call(B, Intrinsic::spv_group_memory_barrier_with_group_sync, {}, {});
    if (op.starts_with("convert.")) {  // convert.<dst kind>.<dst type>.<src kind>.<src type>
      SmallVector<StringRef, 5> p;
      op.split(p, '.');
      char dk = p[1][0], sk = p[3][0];
      Value *x = a(0);
      if (dk == 'f' && sk == 'f') return B.CreateFPCast(x, rt);
      if (dk == 'f') return sk == 's' ? B.CreateSIToFP(x, rt) : B.CreateUIToFP(x, rt);
      if (sk == 'f') return dk == 's' ? B.CreateFPToSI(x, rt) : B.CreateFPToUI(x, rt);
      return B.CreateIntCast(x, rt, dk == 's');
    }

    // textures
    if (key == "sample_texture_2d" || key == "sample_texture_3d") return sample(B, c, a(2), a(4), a(5), a(6));
    if (key == "sample_texture_cube") {
      Value *noOffset = Constant::getNullValue(FixedVectorType::get(I32, 3));
      return sample(B, c, a(2), noOffset, a(3), a(4));
    }
    if (key == "sample_texture_2d_array") return sample(B, c, withLayer(B, a(2), a(3), true), a(5), a(6), a(7));
    if (key == "sample_texture_2d_grad" || key == "sample_texture_2d_array_grad") {
      bool arr = key.size() > 22;
      Tex &t = tex(a(0));
      Value *s = smp(a(1));
      Value *coord = arr ? withLayer(B, a(2), a(3), true) : a(2);
      unsigned o = arr ? 1 : 0;
      return call(B, Intrinsic::spv_resource_samplegrad,
                  {rt, t.handle->getType(), s->getType(), coord->getType(), a(3 + o)->getType(), a(4 + o)->getType(), a(6 + o)->getType()},
                  {t.handle, s, coord, a(3 + o), a(4 + o), a(6 + o)});
    }
    if (key == "gather_texture_2d") {
      Tex &t = tex(a(0));
      Value *s = smp(a(1));
      return call(B, Intrinsic::spv_resource_gather, {rt, t.handle->getType(), s->getType(), a(2)->getType(), a(4)->getType()},
                  {t.handle, s, a(2), a(5), a(4)});
    }
    if (op.starts_with("read_texture_")) {
      Tex &t = tex(a(0));
      Value *coord = t.arrayed ? withLayer(B, a(1), a(2), false) : a(1);
      Value *lod = a(t.arrayed ? 3 : 2);  // for 2d_ms this is the sample index (patched to Sample after codegen)
      Value *noOffset = Constant::getNullValue(coord->getType());
      return call(B, Intrinsic::spv_resource_load_level, {rt, t.handle->getType(), coord->getType(), lod->getType(), noOffset->getType()},
                  {t.handle, coord, lod, noOffset});
    }
    if (op.starts_with("write_texture_")) {
      Tex &t = tex(a(0));
      Value *coord = t.arrayed ? withLayer(B, a(1), a(2), false) : a(1);
      Value *val = a(t.arrayed ? 3 : 2);
      // A store through getpointer(image, coord) becomes OpImageWrite.
      Value *p = B.CreateIntrinsic(PointerType::get(C, 11), Intrinsic::spv_resource_getpointer, {t.handle, coord});
      return B.CreateStore(val, p);
    }
    if (op.starts_with("get_width_texture_") || op.starts_with("get_height_texture_")) {
      Tex &t = tex(a(0));
      return B.CreateExtractElement(dims(B, t, a(1)), op.starts_with("get_width") ? 0u : 1u);
    }
    fail("unsupported intrinsic " + name.str());
  }

  void rewriteCalls() {
    std::vector<CallInst *> calls;
    for (Function &fn : M)  // the entry and AIR helper functions (e.g. SPIRV-Cross's spvFindUMSB)
      for (BasicBlock &bb : fn)
        for (Instruction &i : bb)
          if (auto *c = dyn_cast<CallInst>(&i))
            if (Function *f = c->getCalledFunction(); f && f->getName().starts_with("air.")) calls.push_back(c);
    for (CallInst *c : calls) {
      IRBuilder<> B(c);
      Value *v = translate(B, c, c->getCalledFunction()->getName());
      if (!c->getType()->isVoidTy()) c->replaceAllUsesWith(v);
      c->eraseFromParent();
    }
  }
};

// ---- SPIR-V post-pass: the backend sometimes emits OpSelectionMerge before other instructions of its block;
// SPIR-V wants it right before the block's OpBranchConditional/OpSwitch. Moving the annotation is exact. ----
void placeSelectionMerges(std::vector<uint32_t> &w) {
  std::vector<uint32_t> out(w.begin(), w.begin() + 5), pending;
  for (size_t i = 5; i < w.size();) {
    uint32_t op = w[i] & 0xffff, len = w[i] >> 16;
    if (!len) return;
    bool merge = op == 247;  // OpSelectionMerge
    bool branch = op == 250 || op == 251;
    if (merge && i + len < w.size()) {
      uint32_t next = w[i + len] & 0xffff;
      if (next != 250 && next != 251) {
        pending.assign(w.begin() + i, w.begin() + i + len);
        i += len;
        continue;
      }
    }
    if (branch && !pending.empty()) out.insert(out.end(), pending.begin(), pending.end()), pending.clear();
    if (op >= 249 && op <= 255 && !branch) pending.clear();  // other terminators: nothing to place
    out.insert(out.end(), w.begin() + i, w.begin() + i + len);
    i += len;
  }
  w.swap(out);
}

// ---- SPIR-V post-pass: OpExecutionMode <entry> DepthReplacing (Vulkan requires it with FragDepth) ----
void addDepthReplacing(std::vector<uint32_t> &w) {
  for (size_t i = 5; i < w.size();) {
    uint32_t op = w[i] & 0xffff, len = w[i] >> 16;
    if (!len) break;
    if (op == 15) {  // OpEntryPoint: execution model, entry id, ...
      uint32_t entry = w[i + 2];
      w.insert(w.begin() + i + len, {(3u << 16) | 16u, entry, 12u});  // OpExecutionMode entry DepthReplacing
      return;
    }
    i += len;
  }
}

// ---- SPIR-V post-pass: OpImageFetch on a multisampled image takes the Sample operand, not Lod ----
void patchMultisampleFetch(std::vector<uint32_t> &w) {
  std::set<uint32_t> msTypes, msValues;
  for (size_t i = 5; i < w.size();) {
    uint32_t op = w[i] & 0xffff, len = w[i] >> 16;
    if (!len) break;
    if (op == 25 && w[i + 6] == 1) msTypes.insert(w[i + 1]);                         // OpTypeImage, MS = 1
    if (op == 61 && msTypes.count(w[i + 1])) msValues.insert(w[i + 2]);             // OpLoad of such an image
    if (op == 95 && msValues.count(w[i + 3]) && len > 5 && w[i + 5] == 0x2) w[i + 5] = 0x40;  // Lod -> Sample
    i += len;
  }
}

// ---- SPIR-V post-pass: the backend declares Int8 for resource-name strings; drop it once nothing uses 8-bit ints ----
void dropUnusedInt8(std::vector<uint32_t> &w) {
  for (size_t i = 5; i < w.size();) {
    uint32_t op = w[i] & 0xffff, len = w[i] >> 16;
    if (!len) return;
    if (op == 21 && w[i + 2] == 8) return;  // OpTypeInt 8: still used
    i += len;
  }
  for (size_t i = 5; i < w.size();) {
    uint32_t op = w[i] & 0xffff, len = w[i] >> 16;
    if (op == 17 && w[i + 1] == 39) {  // OpCapability Int8
      w.erase(w.begin() + i, w.begin() + i + len);
      return;
    }
    i += len;
  }
}

uint64_t fnv1a(const char *p, size_t n) {
  uint64_t h = 0xcbf29ce484222325ull;
  for (size_t i = 0; i < n; i++) h = (h ^ (uint8_t)p[i]) * 0x100000001b3ull;
  return h;
}

std::vector<uint32_t> codegen(Module &m, Stage stage, const std::string &llPath) {
  const char *env = stage == Vertex ? "vertex" : stage == Fragment ? "pixel" : "compute";
  Triple triple(std::string("spirv1.6-unknown-vulkan1.3-") + env);
  std::string err;
  const Target *target = TargetRegistry::lookupTarget(triple, err);
  if (!target) fail(err);
  std::unique_ptr<TargetMachine> tm(target->createTargetMachine(triple, "", "", TargetOptions(), std::nullopt));
  m.setTargetTriple(triple);
  m.setDataLayout(tm->createDataLayout());
  {
    // Hand the backend a structured CFG: its own structurizer mishandles some of Metal's control flow.
    LoopAnalysisManager lam;
    FunctionAnalysisManager fam;
    CGSCCAnalysisManager cam;
    ModuleAnalysisManager mam;
    PassBuilder pb(tm.get());
    pb.registerModuleAnalyses(mam);
    pb.registerCGSCCAnalyses(cam);
    pb.registerFunctionAnalyses(fam);
    pb.registerLoopAnalyses(lam);
    pb.crossRegisterProxies(lam, fam, cam, mam);
    ModulePassManager mpm;
    if (auto e = pb.parsePassPipeline(mpm, getenv("AIR2SPV_PIPELINE") ? getenv("AIR2SPV_PIPELINE")
                                      : "function(lower-switch,fix-irreducible,unify-loop-exits,structurizecfg)"))
      fail(toString(std::move(e)));
    mpm.run(m, mam);
  }
  if (!llPath.empty()) {
    std::error_code ec;
    raw_fd_ostream f(llPath, ec);
    m.print(f, nullptr);
  }
  SmallVector<char, 0> buf;
  raw_svector_ostream os(buf);
  legacy::PassManager pm;
  if (tm->addPassesToEmitFile(pm, os, nullptr, CodeGenFileType::ObjectFile))
    fail("target cannot emit SPIR-V");
  pm.run(m);
  std::vector<uint32_t> words(buf.size() / 4);
  memcpy(words.data(), buf.data(), words.size() * 4);
  return words;
}

}  // namespace

// The entry point of a stage and its descriptions.
struct Entry {
  NamedMDNode *list;
  Function *fn;
  MDNode *outs, *ins;
};
bool entryOf(Module &M, const char *stage, Entry &e) {
  e.list = M.getNamedMetadata(stage);
  if (!e.list || e.list->getNumOperands() != 1) return false;
  MDNode *n = e.list->getOperand(0);
  e.fn = cast<Function>(cast<ValueAsMetadata>(n->getOperand(0))->getValue());
  e.outs = cast<MDNode>(n->getOperand(1));
  e.ins = cast<MDNode>(n->getOperand(2));
  return true;
}
MDNode *node(LLVMContext &C, std::vector<Metadata *> ops) { return MDNode::get(C, ops); }
Metadata *text(LLVMContext &C, const char *s) { return MDString::get(C, s); }
Metadata *number(LLVMContext &C, uint64_t v) { return ConstantAsMetadata::get(ConstantInt::get(Type::getInt32Ty(C), v)); }

// A new entry point that will call Roblox's, which gets inlined into it.
Function *wrap(Module &M, Entry &e, Type *ret, std::vector<Type *> &params) {
  std::string name = e.fn->getName().str();
  e.fn->setName(name + ".body");
  e.fn->setLinkage(GlobalValue::InternalLinkage);
  e.fn->removeFnAttr(Attribute::NoInline);
  e.fn->removeFnAttr(Attribute::OptimizeNone);
  e.fn->addFnAttr(Attribute::AlwaysInline);
  auto *fn = Function::Create(FunctionType::get(ret, params, false), GlobalValue::ExternalLinkage, name, M);
  fn->addFnAttr(Attribute::NoUnwind);
  return fn;
}
// Makes `fn` the entry point, inlines Roblox's code and drops what no output needs.
void finishWrap(Module &M, Entry &e, Function *fn, std::vector<Metadata *> outs, std::vector<Metadata *> ins) {
  LLVMContext &C = M.getContext();
  e.list->clearOperands();
  e.list->addOperand(node(C, {ValueAsMetadata::get(fn), node(C, outs), node(C, ins)}));
  for (Function &f : M)
    if (f.isDeclaration() && f.getName().starts_with("air.") && f.onlyReadsMemory()) f.addFnAttr(Attribute::WillReturn), f.addFnAttr(Attribute::NoUnwind);
  LoopAnalysisManager lam;
  FunctionAnalysisManager fam;
  CGSCCAnalysisManager cam;
  ModuleAnalysisManager mam;
  PassBuilder pb;
  pb.registerModuleAnalyses(mam);
  pb.registerCGSCCAnalyses(cam);
  pb.registerFunctionAnalyses(fam);
  pb.registerLoopAnalyses(lam);
  pb.crossRegisterProxies(lam, fam, cam, mam);
  ModulePassManager mpm;
  if (auto err = pb.parsePassPipeline(mpm, "always-inline,globaldce,function(sroa,early-cse,adce)")) fail(toString(std::move(err)));
  mpm.run(M, mam);
}

// Where the fragment shader of a see-through surface finds both positions (Roblox's varyings end at 11).
constexpr const char *NOW = "user(locn14)", *LAST = "user(locn15)";

// Turns a vertex shader that places objects into a motion variant (false if it places none): Roblox's code runs twice,
// the second time reading the buffers that hold the object's place (slot 1 bones, instances or bone indices; 9 instance
// data; 10 bones) from slots 192 + n, where the runtime puts last frame's. `full`: Roblox's own outputs, then both
// positions. Otherwise only the position, both positions as varyings 0 and 1, and a cull distance that drops triangles
// whose corners all stayed where they were (the camera's own motion is known without them).
bool makeMotion(Module &M, bool full) {
  LLVMContext &C = M.getContext();
  Entry e;
  if (!entryOf(M, "air.vertex", e)) return false;
  int position = -1;
  for (unsigned i = 0; i < e.outs->getNumOperands(); i++)
    if (Translator::str(cast<MDNode>(e.outs->getOperand(i))->getOperand(0)) == "air.position") position = i;
  std::vector<Type *> params(e.fn->getFunctionType()->params());
  std::vector<Metadata *> inputs(e.ins->op_begin(), e.ins->op_end());
  std::map<unsigned, unsigned> swap;  // original argument -> last frame's
  for (const MDOperand &op : e.ins->operands()) {
    auto *md = cast<MDNode>(op);
    if (Translator::str(md->getOperand(1)) != "air.buffer") continue;
    int64_t slot = Translator::after(md, "air.location_index"), size = Translator::after(md, "air.arg_type_size");
    bool places = (slot == 1 && (size == 3456 || size == 8176 || size == 1152)) || (slot == 9 && size == 112) ||
                  (slot == 10 && (size == 3456 || size == 48));
    if (!places) continue;
    std::vector<Metadata *> ops(md->op_begin(), md->op_end());
    ops[0] = number(C, params.size());
    for (size_t i = 0; i + 1 < ops.size(); i++)
      if (Translator::str(md->getOperand(i)) == "air.location_index") ops[i + 1] = number(C, 192 + slot);
    unsigned arg = Translator::num(md->getOperand(0));
    swap[arg] = params.size();
    params.push_back(params[arg]);
    inputs.push_back(node(C, ops));
  }
  if (swap.empty() || position < 0) return false;

  Type *f32 = Type::getFloatTy(C), *v4 = FixedVectorType::get(f32, 4), *own = e.fn->getReturnType();
  auto *ownStruct = dyn_cast<StructType>(own);
  std::vector<Type *> fields;
  std::vector<Metadata *> outputs;
  if (full) {
    if (ownStruct) fields.assign(ownStruct->element_begin(), ownStruct->element_end());
    else fields.push_back(own);
    outputs.assign(e.outs->op_begin(), e.outs->op_end());
  } else {
    fields.push_back(v4);
    outputs.push_back(node(C, {text(C, "air.position")}));
  }
  unsigned extra = fields.size();
  for (const char *where : {full ? NOW : "user(locn0)", full ? LAST : "user(locn1)"}) {
    fields.push_back(v4);
    outputs.push_back(node(C, {text(C, "air.vertex_output"), text(C, where)}));
  }
  if (!full) {
    fields.push_back(ArrayType::get(f32, 1));
    outputs.push_back(node(C, {text(C, "starlight.cull")}));
  }
  auto *ret = StructType::get(C, fields);
  Function *orig = e.fn, *fn = wrap(M, e, ret, params);
  IRBuilder<> B(BasicBlock::Create(C, "entry", fn));
  Value *result[2], *pos[2];
  for (unsigned run = 0; run < 2; run++) {
    std::vector<Value *> args;
    for (unsigned i = 0; i < orig->arg_size(); i++) args.push_back(fn->getArg(run && swap.count(i) ? swap[i] : i));
    result[run] = B.CreateCall(orig, args);
    pos[run] = ownStruct ? B.CreateExtractValue(result[run], position) : result[run];
  }
  Value *v = PoisonValue::get(ret);
  for (unsigned i = 0; i < extra; i++)
    v = B.CreateInsertValue(v, !full ? pos[0] : ownStruct ? B.CreateExtractValue(result[0], i) : result[0], i);
  v = B.CreateInsertValue(v, pos[0], extra);
  v = B.CreateInsertValue(v, pos[1], extra + 1);
  if (!full) {
    // Moved: more than 1e-5 of the screen in x or y (an 85th of a pixel at 1707).
    Value *w = B.CreateExtractElement(pos[0], 3), *w1 = B.CreateExtractElement(pos[1], 3);
    Value *moved = B.getFalse();
    for (unsigned i = 0; i < 2; i++) {
      Value *a = B.CreateFMul(B.CreateExtractElement(pos[0], i), w1), *b = B.CreateFMul(B.CreateExtractElement(pos[1], i), w);
      Value *d = B.CreateUnaryIntrinsic(Intrinsic::fabs, B.CreateFSub(a, b));
      Value *limit = B.CreateUnaryIntrinsic(Intrinsic::fabs, B.CreateFMul(B.CreateFMul(w, w1), ConstantFP::get(f32, 1e-5)));
      moved = B.CreateOr(moved, B.CreateFCmpOGT(d, limit));
    }
    v = B.CreateInsertValue(v, B.CreateSelect(moved, ConstantFP::get(f32, 1.0), ConstantFP::get(f32, -1.0)), {extra + 2, 0});
  }
  B.CreateRet(v);
  finishWrap(M, e, fn, outputs, inputs);
  // A constant depth: a flat helper pass, with no place in the world to follow.
  Value *at = FindInsertedValue(cast<ReturnInst>(fn->back().getTerminator())->getReturnValue(), extra);
  Value *z = at ? findScalarElement(at, 2) : nullptr;
  return !z || !isa<Constant>(z);
}

// Turns a fragment shader into one for the motion of see-through surfaces: where the surface is what the eye follows, it
// writes where that was last frame (x, y, z over w) and its depth now; elsewhere nothing. That is where Roblox's colour is
// at least 30 % opaque, or at least 5 % and changing by a quarter from pixel to pixel: thin lines seen from afar are faint
// everywhere. Evenly faint surfaces (glass) leave the motion to what is behind them (`upscale::selftest` measures both).
bool makeCoverage(Module &M) {
  LLVMContext &C = M.getContext();
  Entry e;
  if (!entryOf(M, "air.fragment", e)) return false;
  int color = -1;
  for (unsigned i = 0; i < e.outs->getNumOperands(); i++) {
    auto *o = cast<MDNode>(e.outs->getOperand(i));
    if (Translator::str(o->getOperand(0)) == "air.render_target" && Translator::num(o->getOperand(1)) == 0) color = i;
  }
  Type *f32 = Type::getFloatTy(C), *v4 = FixedVectorType::get(f32, 4), *own = e.fn->getReturnType();
  if (color < 0 || (own->isStructTy() ? own->getStructElementType(color) : own) != v4) return false;
  std::vector<Type *> params(e.fn->getFunctionType()->params());
  std::vector<Metadata *> inputs(e.ins->op_begin(), e.ins->op_end());
  for (const char *where : {NOW, LAST}) {
    inputs.push_back(node(C, {number(C, params.size()), text(C, "air.fragment_input"), text(C, where)}));
    params.push_back(v4);
  }
  Function *orig = e.fn, *fn = wrap(M, e, StructType::get(C, ArrayRef<Type *>(v4)), params);
  IRBuilder<> B(BasicBlock::Create(C, "entry", fn));
  std::vector<Value *> args;
  for (unsigned i = 0; i < orig->arg_size(); i++) args.push_back(fn->getArg(i));
  Value *now = fn->getArg(orig->arg_size()), *last = fn->getArg(orig->arg_size() + 1);
  Value *r = B.CreateCall(orig, args);
  Value *alpha = B.CreateExtractElement(own->isStructTy() ? B.CreateExtractValue(r, color) : r, 3);
  Value *w = B.CreateExtractElement(last, 3);
  Value *change = B.CreateCall(M.getOrInsertFunction("air.fwidth.f32", f32, f32), {alpha});
  Value *fine = B.CreateAnd(B.CreateFCmpOGE(alpha, ConstantFP::get(f32, 0.05)), B.CreateFCmpOGE(change, B.CreateFMul(alpha, ConstantFP::get(f32, 0.25))));
  Value *seen = B.CreateAnd(B.CreateOr(B.CreateFCmpOGE(alpha, ConstantFP::get(f32, 0.3)), fine), B.CreateFCmpOGT(w, ConstantFP::get(f32, 0.0)));
  auto *hide = BasicBlock::Create(C, "hide", fn), *done = BasicBlock::Create(C, "done", fn);
  B.CreateCondBr(seen, done, hide);
  B.SetInsertPoint(hide);
  B.CreateCall(M.getOrInsertFunction("air.discard_fragment", Type::getVoidTy(C)));
  B.CreateBr(done);
  B.SetInsertPoint(done);
  Value *v = PoisonValue::get(v4);
  for (unsigned i = 0; i < 3; i++) v = B.CreateInsertElement(v, B.CreateFDiv(B.CreateExtractElement(last, i), w), i);
  v = B.CreateInsertElement(v, B.CreateFDiv(B.CreateExtractElement(now, 2), B.CreateExtractElement(now, 3)), 3);
  B.CreateRet(B.CreateInsertValue(PoisonValue::get(fn->getReturnType()), v, 0));
  finishWrap(M, e, fn, {node(C, {text(C, "air.render_target"), number(C, 0), number(C, 0)})}, inputs);
  return true;
}

// Translate one metallib, or a variant of it ('m', 'o', 'a'; 0: itself); false (after printing why) if it cannot be translated.
bool translateOne(StringRef lib, long n, const char *hash, const std::string &out, bool writeLL, char variant) {
  try {
    size_t w = lib.find(StringRef("\xde\xc0\x17\x0b", 4));
    if (w == StringRef::npos) fail("no bitcode wrapper");
    uint32_t hdr[5];
    memcpy(hdr, lib.data() + w, sizeof hdr);
    LLVMContext ctx;
    auto mod = parseBitcodeFile(MemoryBufferRef(lib.substr(w + hdr[2], hdr[3]), "air"), ctx);
    if (!mod) fail(toString(mod.takeError()));
    if (variant && !(variant == 'a' ? makeCoverage(**mod) : makeMotion(**mod, variant == 'o'))) return true;
    std::string file = out + "/" + hash + (variant ? std::string(".") + variant : "");
    Translator t(**mod);
    t.variant = variant;
    t.run();
    std::string verr;
    raw_string_ostream vs(verr);
    if (verifyModule(**mod, &vs)) fail("verifier: " + verr.substr(0, 300));
    std::vector<uint32_t> spv = codegen(**mod, t.stage, writeLL ? file + ".ll" : "");
    patchMultisampleFetch(spv);
    placeSelectionMerges(spv);
    if (t.writesDepth) addDepthReplacing(spv);
    // Optimize (also drops the resource-name variables the backend emits) and validate every shader.
    std::string msgs;
    auto consumer = [&](spv_message_level_t, const char *, const spv_position_t &pos, const char *m) {
      msgs += std::to_string(pos.index) + ": " + m + "\n";
    };
    spvtools::Optimizer opt(SPV_ENV_VULKAN_1_3);
    opt.SetMessageConsumer(consumer);
    opt.RegisterPerformancePasses(/*preserve_interface=*/true)
        .RegisterPass(spvtools::CreateTrimCapabilitiesPass())
        .RegisterPass(spvtools::CreateStripDebugInfoPass());
    std::vector<uint32_t> optimized;
    if (!getenv("AIR2SPV_NO_OPT")) {
      if (!opt.Run(spv.data(), spv.size(), &optimized)) fail("spirv-opt: " + msgs);
      spv.swap(optimized);
    }
    dropUnusedInt8(spv);
    if (variant == 'm') spv.insert(spv.begin() + 5, {(2u << 16) | 17u, 33u});  // OpCapability CullDistance
    spvtools::SpirvTools tools(SPV_ENV_VULKAN_1_3);
    tools.SetMessageConsumer(consumer);
    if (!tools.Validate(spv)) fail("invalid SPIR-V: " + msgs.substr(0, 400));
    std::ofstream(file + ".spv", std::ios::binary).write((const char *)spv.data(), spv.size() * 4);
    std::string line = std::string(hash) + ' ' + std::to_string(n) + ' ' + (variant ? variant : "vfc"[t.stage]);
    for (auto &s : t.notes) line += ' ' + s;
    line += '\n';
    int fd = open((out + "/" + INDEX).c_str(), O_WRONLY | O_APPEND | O_CREAT, 0644);
    if (fd < 0 || write(fd, line.data(), line.size()) != (ssize_t)line.size()) fail("cannot write the index");
    close(fd);
    return true;
  } catch (std::exception &e) {
    fprintf(stderr, "%ld %s %c: %s\n", n, hash, variant ? variant : ' ', e.what());
    return false;
  }
}

int main(int argc, char **argv) {
  if (argc < 3) {
    fprintf(stderr, "usage: air2spv <shaders_metal_osx.pack> <outdir> [--ll] [--only N] [-j N]\n");
    return 2;
  }
  bool writeLL = false;
  long only = -1, jobs = sysconf(_SC_NPROCESSORS_ONLN);
  for (int i = 3; i < argc; i++) {
    if (!strcmp(argv[i], "--ll")) writeLL = true;
    else if (!strcmp(argv[i], "--only") && i + 1 < argc) only = strtol(argv[++i], nullptr, 10);
    else if (!strcmp(argv[i], "-j") && i + 1 < argc) jobs = strtol(argv[++i], nullptr, 10);
  }
  // Loop strength reduction turns indexed loads into pointer phis, which crash the SPIR-V backend's
  // pointer-cast legalization (LLVM 23.1.7).
  const char *opts[] = {"air2spv", "-disable-lsr"};
  cl::ParseCommandLineOptions(2, opts);
  LLVMInitializeSPIRVTargetInfo();
  LLVMInitializeSPIRVTarget();
  LLVMInitializeSPIRVTargetMC();
  LLVMInitializeSPIRVAsmPrinter();

  auto pack = MemoryBuffer::getFile(argv[1]);
  if (!pack) {
    fprintf(stderr, "cannot read %s\n", argv[1]);
    return 1;
  }
  StringRef d = (*pack)->getBuffer();
  std::string out = argv[2];
  unlink((out + "/" + INDEX).c_str());
  // One child process per shader: parallel, and a crash in the backend costs only that shader.
  std::map<pid_t, std::pair<long, std::string>> running;
  int ok = 0, failed = 0;
  auto reap = [&]() {
    int status;
    pid_t pid = wait(&status);
    auto [n, hash] = running[pid];
    running.erase(pid);
    if (WIFEXITED(status) && WEXITSTATUS(status) == 0) ok++;
    else {
      failed++;
      if (WIFSIGNALED(status)) fprintf(stderr, "%ld %s: crashed (signal %d)\n", n, hash.c_str(), WTERMSIG(status));
    }
  };
  long n = -1;
  for (size_t i = d.find("MTLB"); i != StringRef::npos; i = d.find("MTLB", i)) {
    uint64_t size;
    memcpy(&size, d.data() + i + 16, 8);
    StringRef lib = d.substr(i, size);
    i += size;
    if (++n != only && only >= 0) continue;
    char hash[17];
    snprintf(hash, sizeof hash, "%016llx", (unsigned long long)fnv1a(lib.data(), lib.size()));
    while ((long)running.size() >= jobs) reap();
    fflush(stderr);
    pid_t pid = fork();
    if (pid == 0) {
      bool done = translateOne(lib, n, hash, out, writeLL, 0);
      // Extras: without them an object keeps the camera's motion.
      for (char variant : {'m', 'o', 'a'}) translateOne(lib, n, hash, out, writeLL, variant);
      _exit(done ? 0 : 1);
    }
    running[pid] = {n, hash};
  }
  while (!running.empty()) reap();
  fprintf(stderr, "%d translated, %d failed\n", ok, failed);
  return failed ? 1 : 0;
}
