// Browser wasi:webgpu shim: the browser's own WebGPU, whose API the WIT follows.
//
// Each resource is a class over the browser's object. jco hands a method what
// the WIT says, with camelCase names; `toNative` turns that into what the
// browser takes. Dropping a resource leaves its object to the browser's
// garbage collector, since a bind group may still use a buffer the guest
// dropped.

const OBJECT = Symbol("object");

class Resource {
  constructor(object) {
    this[OBJECT] = object;
  }
}

// Enum cases whose WIT name is not the browser's.
const RENAMED = {
  d1: "1d",
  d2: "2d",
  "d2-array": "2d-array",
  d3: "3d",
  "texture-compression-bc-sliced3d": "texture-compression-bc-sliced-3d",
  "texture-compression-astc-sliced3d": "texture-compression-astc-sliced-3d",
  unorm1010102: "unorm10-10-10-2",
};
const WIT_NAMES = Object.fromEntries(Object.entries(RENAMED).map(([wit, web]) => [web, wit]));
const enumToNative = (name) => RENAMED[name] ?? name.replace(/^astc(?=\d)/, "astc-");
const enumToWit = (name) => WIT_NAMES[name] ?? name.replace(/^astc-/, "astc");

const kebab = (pascal) => pascal.replace(/(?!^)[A-Z]/g, (c) => `-${c}`).toLowerCase();
const constant = (camel) => camel.replace(/[A-Z]/g, (c) => `_${c}`).toUpperCase();
const camel = (constant) => constant.toLowerCase().replace(/_(\w)/g, (_, c) => c.toUpperCase());

/** The bits of `flags`, which `namespace` (such as `GPUBufferUsage`) numbers. */
function bits(namespace, flags) {
  let all = 0;
  for (const [name, set] of Object.entries(flags)) {
    if (!set) continue;
    const bit = namespace[constant(name)];
    if (bit === undefined) throw new TypeError(`this browser's WebGPU has no flag ${constant(name)}`);
    all |= bit;
  }
  return all;
}

const flagsOf = (namespace, all) =>
  Object.fromEntries(Object.entries(namespace).map(([name, bit]) => [camel(name), (all & bit) !== 0]));

const enums = (value) => (Array.isArray(value) ? value.map((v) => v && enumToNative(v)) : enumToNative(value));

// The fields holding a renamed enum, or flags one namespace numbers. `usage`
// is a buffer's or a texture's, so the methods taking one convert it.
const FIELDS = {
  colorFormats: enums,
  depthStencilFormat: enums,
  dimension: enums,
  format: enums,
  requiredFeatures: enums,
  textureBindingViewDimension: enums,
  viewDimension: enums,
  viewFormats: enums,
  visibility: (flags) => bits(GPUShaderStage, flags),
  writeMask: (flags) => bits(GPUColorWrite, flags),
};

function toNative(value) {
  if (typeof value === "bigint") return Number(value);
  if (typeof value !== "object" || value === null || ArrayBuffer.isView(value)) return value;
  if (value instanceof Resource) return value[OBJECT];
  if (Array.isArray(value)) return value.map(toNative);
  // A variant: WebGPU takes its payload, or the name of a case without one.
  if ("tag" in value) return value.val === undefined ? value.tag : toNative(value.val);
  return Object.fromEntries(
    Object.entries(value)
      .filter(([, v]) => v !== undefined)
      .map(([name, v]) => [name, (FIELDS[name] ?? toNative)(v)]),
  );
}

const withUsage = (namespace, descriptor) =>
  toNative({ ...descriptor, usage: descriptor.usage && bits(namespace, descriptor.usage) });

/** `error` as the `err` of the WIT's result, `{ kind, message }`. */
function failure(error) {
  const tag = error.name === "GPUPipelineError" ? "gpu-pipeline-error" : kebab(error.name);
  const payload = { kind: { tag, val: error.reason }, message: error.message };
  return Object.assign(new Error(error.message), { payload });
}

function fallible(body) {
  try {
    return body();
  } catch (e) {
    throw failure(e);
  }
}

async function fallibleAsync(promise) {
  try {
    return await promise;
  } catch (e) {
    throw failure(e);
  }
}

const same = (value) => value;
const nothing = () => {};
const as = (Class) => (object) => new Class(object);

/** Give `Class` a method per entry that calls the browser's of that name and converts its result. */
function calls(Class, methods) {
  for (const [name, result] of Object.entries(methods)) {
    Class.prototype[name] = function (...args) {
      return result(this[OBJECT][name](...args.map(toNative)));
    };
  }
}

/** Give `Class` a method per entry that reads the browser's attribute of that name and converts it. */
function reads(Class, attributes) {
  for (const [name, result] of Object.entries(attributes)) {
    Class.prototype[name] = function () {
      return result(this[OBJECT][name]);
    };
  }
}

class Labelled extends Resource {
  setLabel(label) {
    this[OBJECT].label = label;
  }
}
reads(Labelled, { label: same });

class DebugCommands extends Labelled {}
calls(DebugCommands, { pushDebugGroup: nothing, popDebugGroup: nothing, insertDebugMarker: nothing });

class BindingCommands extends DebugCommands {
  setBindGroup(index, group, offsets, start, length) {
    const object = this[OBJECT];
    if (offsets === undefined) return object.setBindGroup(index, toNative(group));
    fallible(() =>
      object.setBindGroup(index, toNative(group), Uint32Array.from(offsets), Number(start ?? 0n), length ?? offsets.length),
    );
  }
}
calls(BindingCommands, { setImmediates: nothing });

class RenderCommands extends BindingCommands {}
calls(RenderCommands, {
  setPipeline: nothing,
  setIndexBuffer: nothing,
  setVertexBuffer: nothing,
  draw: nothing,
  drawIndexed: nothing,
  drawIndirect: nothing,
  drawIndexedIndirect: nothing,
});

class GpuBindGroup extends Labelled {}
class GpuBindGroupLayout extends Labelled {}
class GpuCommandBuffer extends Labelled {}
class GpuPipelineLayout extends Labelled {}
class GpuRenderBundle extends Labelled {}
class GpuSampler extends Labelled {}
class GpuTextureView extends Labelled {}

class GpuComputePipeline extends Labelled {}
calls(GpuComputePipeline, { getBindGroupLayout: as(GpuBindGroupLayout) });
class GpuRenderPipeline extends Labelled {}
calls(GpuRenderPipeline, { getBindGroupLayout: as(GpuBindGroupLayout) });

class GpuComputePassEncoder extends BindingCommands {}
calls(GpuComputePassEncoder, {
  setPipeline: nothing,
  dispatchWorkgroups: nothing,
  dispatchWorkgroupsIndirect: nothing,
  end: nothing,
});

class GpuRenderPassEncoder extends RenderCommands {}
calls(GpuRenderPassEncoder, {
  setViewport: nothing,
  setScissorRect: nothing,
  setBlendConstant: nothing,
  setStencilReference: nothing,
  beginOcclusionQuery: nothing,
  endOcclusionQuery: nothing,
  executeBundles: nothing,
  end: nothing,
});

class GpuRenderBundleEncoder extends RenderCommands {}
calls(GpuRenderBundleEncoder, { finish: as(GpuRenderBundle) });

class GpuCommandEncoder extends DebugCommands {
  copyBufferToBuffer(source, sourceOffset, destination, destinationOffset, size) {
    this[OBJECT].copyBufferToBuffer(
      ...[source, sourceOffset ?? 0, destination, destinationOffset ?? 0, size].map(toNative),
    );
  }
}
calls(GpuCommandEncoder, {
  beginRenderPass: as(GpuRenderPassEncoder),
  beginComputePass: as(GpuComputePassEncoder),
  copyBufferToTexture: nothing,
  copyTextureToBuffer: nothing,
  copyTextureToTexture: nothing,
  clearBuffer: nothing,
  resolveQuerySet: nothing,
  finish: as(GpuCommandBuffer),
});

class GpuBuffer extends Labelled {
  usage() {
    return flagsOf(GPUBufferUsage, this[OBJECT].usage);
  }
  async mapAsync(mode, ...range) {
    await fallibleAsync(this[OBJECT].mapAsync(bits(GPUMapMode, mode), ...range.map(toNative)));
  }
  getMappedRangeGetWithCopy(...range) {
    return new Uint8Array(fallible(() => this[OBJECT].getMappedRange(...range.map(toNative))));
  }
  getMappedRangeSetWithCopy(data, ...range) {
    fallible(() => new Uint8Array(this[OBJECT].getMappedRange(...range.map(toNative))).set(data));
  }
  unmap() {
    fallible(() => this[OBJECT].unmap());
  }
}
calls(GpuBuffer, { destroy: nothing });
reads(GpuBuffer, { size: BigInt, mapState: same });

class GpuTexture extends Labelled {
  createView(descriptor) {
    return new GpuTextureView(this[OBJECT].createView(descriptor && withUsage(GPUTextureUsage, descriptor)));
  }
  usage() {
    return flagsOf(GPUTextureUsage, this[OBJECT].usage);
  }
  textureBindingViewDimension() {
    const dimension = this[OBJECT].textureBindingViewDimension;
    return dimension && enumToWit(dimension);
  }
}
calls(GpuTexture, { destroy: nothing });
reads(GpuTexture, {
  width: same,
  height: same,
  depthOrArrayLayers: same,
  mipLevelCount: same,
  sampleCount: same,
  dimension: enumToWit,
  format: enumToWit,
});

class GpuQuerySet extends Labelled {}
calls(GpuQuerySet, { destroy: nothing });
reads(GpuQuerySet, { type: same, count: same });

class GpuCompilationMessage extends Resource {}
reads(GpuCompilationMessage, {
  message: same,
  type: same,
  lineNum: BigInt,
  linePos: BigInt,
  offset: BigInt,
  length: BigInt,
});

class GpuCompilationInfo extends Resource {}
reads(GpuCompilationInfo, { messages: (messages) => messages.map(as(GpuCompilationMessage)) });

class GpuShaderModule extends Labelled {
  async getCompilationInfo() {
    return new GpuCompilationInfo(await this[OBJECT].getCompilationInfo());
  }
}

class GpuError extends Resource {
  kind() {
    return { tag: kebab(this[OBJECT].constructor.name.slice("GPU".length)) };
  }
}
reads(GpuError, { message: same });

class GpuDeviceLostInfo extends Resource {}
reads(GpuDeviceLostInfo, { reason: same, message: same });

class GpuSupportedFeatures extends Resource {}
calls(GpuSupportedFeatures, { has: same });
class WgslLanguageFeatures extends Resource {}
calls(WgslLanguageFeatures, { has: same });

class GpuSupportedLimits extends Resource {}
reads(GpuSupportedLimits, {
  maxTextureDimension1D: same,
  maxTextureDimension2D: same,
  maxTextureDimension3D: same,
  maxTextureArrayLayers: same,
  maxBindGroups: same,
  maxBindGroupsPlusVertexBuffers: same,
  // A browser without immediates allows none.
  maxImmediateSize: (size) => size ?? 0,
  maxBindingsPerBindGroup: same,
  maxDynamicUniformBuffersPerPipelineLayout: same,
  maxDynamicStorageBuffersPerPipelineLayout: same,
  maxSampledTexturesPerShaderStage: same,
  maxSamplersPerShaderStage: same,
  maxStorageBuffersPerShaderStage: same,
  maxStorageTexturesPerShaderStage: same,
  maxUniformBuffersPerShaderStage: same,
  maxUniformBufferBindingSize: BigInt,
  maxStorageBufferBindingSize: BigInt,
  minUniformBufferOffsetAlignment: same,
  minStorageBufferOffsetAlignment: same,
  maxVertexBuffers: same,
  maxBufferSize: BigInt,
  maxVertexAttributes: same,
  maxVertexBufferArrayStride: same,
  maxInterStageShaderVariables: same,
  maxColorAttachments: same,
  maxColorAttachmentBytesPerSample: same,
  maxComputeWorkgroupStorageSize: same,
  maxComputeInvocationsPerWorkgroup: same,
  maxComputeWorkgroupSizeX: same,
  maxComputeWorkgroupSizeY: same,
  maxComputeWorkgroupSizeZ: same,
  maxComputeWorkgroupsPerDimension: same,
});
// A browser without a limit of its own for one stage holds it to every stage's.
for (const kind of ["Buffers", "Textures"]) {
  for (const stage of ["Vertex", "Fragment"]) {
    GpuSupportedLimits.prototype[`maxStorage${kind}In${stage}Stage`] = function () {
      const limits = this[OBJECT];
      return limits[`maxStorage${kind}In${stage}Stage`] ?? limits[`maxStorage${kind}PerShaderStage`];
    };
  }
}

class GpuAdapterInfo extends Resource {}
reads(GpuAdapterInfo, {
  vendor: same,
  architecture: same,
  device: same,
  description: same,
  subgroupMinSize: same,
  subgroupMaxSize: same,
  isFallbackAdapter: same,
});

class GpuQueue extends Labelled {
  async onSubmittedWorkDone() {
    await this[OBJECT].onSubmittedWorkDone();
  }
  writeBufferWithCopy(...args) {
    fallible(() => this[OBJECT].writeBuffer(...args.map(toNative)));
  }
  writeTextureWithCopy(...args) {
    this[OBJECT].writeTexture(...args.map(toNative));
  }
}
calls(GpuQueue, { submit: nothing });

class GpuDevice extends Labelled {
  createBuffer(descriptor) {
    return new GpuBuffer(this[OBJECT].createBuffer(withUsage(GPUBufferUsage, descriptor)));
  }
  createTexture(descriptor) {
    return new GpuTexture(this[OBJECT].createTexture(withUsage(GPUTextureUsage, descriptor)));
  }
  async createComputePipelineAsync(descriptor) {
    return new GpuComputePipeline(await fallibleAsync(this[OBJECT].createComputePipelineAsync(toNative(descriptor))));
  }
  async createRenderPipelineAsync(descriptor) {
    return new GpuRenderPipeline(await fallibleAsync(this[OBJECT].createRenderPipelineAsync(toNative(descriptor))));
  }
  createQuerySet(descriptor) {
    return new GpuQuerySet(fallible(() => this[OBJECT].createQuerySet(toNative(descriptor))));
  }
  async lost() {
    return new GpuDeviceLostInfo(await this[OBJECT].lost);
  }
  async popErrorScope() {
    const error = await fallibleAsync(this[OBJECT].popErrorScope());
    return error ? new GpuError(error) : undefined;
  }
  onUncapturedError() {
    const object = this[OBJECT];
    let listener;
    return new ReadableStream({
      start(controller) {
        listener = (event) => controller.enqueue(new GpuError(event.error));
        object.addEventListener("uncapturederror", listener);
      },
      cancel() {
        object.removeEventListener("uncapturederror", listener);
      },
    });
  }
}
calls(GpuDevice, {
  destroy: nothing,
  createSampler: as(GpuSampler),
  createBindGroupLayout: as(GpuBindGroupLayout),
  createPipelineLayout: as(GpuPipelineLayout),
  createBindGroup: as(GpuBindGroup),
  createShaderModule: as(GpuShaderModule),
  createComputePipeline: as(GpuComputePipeline),
  createRenderPipeline: as(GpuRenderPipeline),
  createCommandEncoder: as(GpuCommandEncoder),
  createRenderBundleEncoder: as(GpuRenderBundleEncoder),
  pushErrorScope: nothing,
});
reads(GpuDevice, {
  features: as(GpuSupportedFeatures),
  limits: as(GpuSupportedLimits),
  adapterInfo: as(GpuAdapterInfo),
  queue: as(GpuQueue),
});

class GpuAdapter extends Resource {
  async requestDevice(descriptor) {
    return new GpuDevice(await fallibleAsync(this[OBJECT].requestDevice(toNative(descriptor))));
  }
}
reads(GpuAdapter, { features: as(GpuSupportedFeatures), limits: as(GpuSupportedLimits), info: as(GpuAdapterInfo) });

class Gpu extends Resource {
  async requestAdapter(options) {
    // A browser without WebGPU has no `navigator.gpu`, so no adapter.
    const adapter = await this[OBJECT]?.requestAdapter(toNative(options));
    return adapter ? new GpuAdapter(adapter) : undefined;
  }
}
calls(Gpu, { getPreferredCanvasFormat: enumToWit });
reads(Gpu, { wgslLanguageFeatures: as(WgslLanguageFeatures) });

// A WebIDL record, which the WIT makes a resource. The object holds what
// WebGPU takes, so a descriptor's field converts to it as any resource does.
class WebRecord extends Resource {
  constructor() {
    super(Object.create(null));
  }
  add(key, value) {
    this[OBJECT][key] = toNative(value);
  }
  has(key) {
    return key in this[OBJECT];
  }
  remove(key) {
    delete this[OBJECT][key];
  }
  keys() {
    return Object.keys(this[OBJECT]);
  }
  values() {
    return this.keys().map((key) => this.stored(key));
  }
  entries() {
    return this.keys().map((key) => [key, this.stored(key)]);
  }
}

class RecordGpuPipelineConstantValue extends WebRecord {
  stored(key) {
    return this[OBJECT][key];
  }
  get(key) {
    return this.stored(key);
  }
}

class RecordOptionGpuSize64 extends WebRecord {
  stored(key) {
    const size = this[OBJECT][key];
    return size === undefined ? undefined : BigInt(size);
  }
  get(key) {
    return this.has(key) ? { tag: "some", val: this.stored(key) } : { tag: "none" };
  }
}

// No function of the WIT returns either of these.
class GpuCanvasContext extends Resource {}
class GpuUncapturedErrorEvent extends Resource {}

export const webgpu = {
  Gpu,
  GpuAdapter,
  GpuAdapterInfo,
  GpuBindGroup,
  GpuBindGroupLayout,
  GpuBuffer,
  GpuCanvasContext,
  GpuCommandBuffer,
  GpuCommandEncoder,
  GpuCompilationInfo,
  GpuCompilationMessage,
  GpuComputePassEncoder,
  GpuComputePipeline,
  GpuDevice,
  GpuDeviceLostInfo,
  GpuError,
  GpuPipelineLayout,
  GpuQuerySet,
  GpuQueue,
  GpuRenderBundle,
  GpuRenderBundleEncoder,
  GpuRenderPassEncoder,
  GpuRenderPipeline,
  GpuSampler,
  GpuShaderModule,
  GpuSupportedFeatures,
  GpuSupportedLimits,
  GpuTexture,
  GpuTextureView,
  GpuUncapturedErrorEvent,
  RecordGpuPipelineConstantValue,
  RecordOptionGpuSize64,
  WgslLanguageFeatures,
  getGpu: () => new Gpu(globalThis.navigator?.gpu),
};
