#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <CoreVideo/CoreVideo.h>
#import <mach/mach.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

static int sample(const char *stage, id<MTLDevice> device) {
    task_vm_info_data_t vm = {0};
    mach_msg_type_number_t count = TASK_VM_INFO_COUNT;
    if (task_info(mach_task_self(), TASK_VM_INFO, (task_info_t)&vm, &count) != KERN_SUCCESS ||
        count < TASK_VM_INFO_REV1_COUNT) {
        fprintf(stderr, "ERROR: task physical footprint unavailable\n");
        return 0;
    }
    printf("stage=%s phys_footprint_bytes=%llu device_allocated_bytes=%llu\n",
           stage, (unsigned long long)vm.phys_footprint,
           (unsigned long long)(device ? device.currentAllocatedSize : 0));
    return 1;
}

static int videoInterop(id<MTLDevice> device) {
    CVMetalTextureCacheRef cache = NULL;
    CVPixelBufferRef pixel = NULL;
    CVMetalTextureRef luma = NULL, chroma = NULL;
    CVReturn status = CVMetalTextureCacheCreate(NULL, NULL, device, NULL, &cache);
    if (status != kCVReturnSuccess || !cache) goto finish;
    if (!sample("cv_cache_empty", device)) { status = kCVReturnError; goto finish; }
    {
        NSDictionary *attrs = @{
            (__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey: @{},
            (__bridge NSString *)kCVPixelBufferMetalCompatibilityKey: @YES
        };
        status = CVPixelBufferCreate(NULL, 16, 16, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                                     (__bridge CFDictionaryRef)attrs, &pixel);
    }
    if (status != kCVReturnSuccess || !pixel) goto finish;
    status = CVMetalTextureCacheCreateTextureFromImage(NULL, cache, pixel, NULL,
                 MTLPixelFormatR8Unorm, 16, 16, 0, &luma);
    if (status != kCVReturnSuccess || !luma) goto finish;
    status = CVMetalTextureCacheCreateTextureFromImage(NULL, cache, pixel, NULL,
                 MTLPixelFormatRG8Unorm, 8, 8, 1, &chroma);
finish:;
    int ok = status == kCVReturnSuccess && luma && chroma &&
             CVMetalTextureGetTexture(luma) != nil && CVMetalTextureGetTexture(chroma) != nil;
    if (!ok) fprintf(stderr, "NOT_EXERCISED: CoreVideo/Metal plane interop, CVReturn=%d\n", (int)status);
    if (chroma) CFRelease(chroma);
    if (luma) CFRelease(luma);
    if (pixel) CFRelease(pixel);
    if (cache) CFRelease(cache);
    return ok;
}

int main(void) {
    @autoreleasepool {
        if (!sample("process_before_device", nil)) return 1;
        id<MTLDevice> device = MTLCreateSystemDefaultDevice();
        if (!device) { puts("NOT_EXERCISED: no system Metal device"); return 77; }
        printf("device=%s unified_memory=%d\n", device.name.UTF8String, device.hasUnifiedMemory);
        if (!sample("system_device", device)) return 1;
        id<MTLCommandQueue> queue = [device newCommandQueue];
        const NSUInteger bytes = 4 * 1024 * 1024;
        id<MTLBuffer> src = [device newBufferWithLength:bytes options:MTLResourceStorageModeShared];
        id<MTLBuffer> dst = [device newBufferWithLength:bytes options:MTLResourceStorageModeShared];
        if (!queue || !src || !dst || !src.contents || !dst.contents) {
            fputs("NOT_EXERCISED: queue or shared Metal buffers unavailable\n", stderr);
            return 77;
        }
        memset(src.contents, 0x5a, bytes);
        memset(dst.contents, 0, bytes);
        for (unsigned frame = 1; frame <= 24; ++frame) {
            @autoreleasepool {
                uint8_t *input = src.contents;
                input[0] = (uint8_t)frame;
                id<MTLCommandBuffer> cb = [queue commandBuffer];
                id<MTLBlitCommandEncoder> blit = [cb blitCommandEncoder];
                if (!cb || !blit) { fputs("ERROR: no Metal command encoder\n", stderr); return 1; }
                [blit copyFromBuffer:src sourceOffset:0 toBuffer:dst destinationOffset:0 size:bytes];
                [blit endEncoding];
                [cb commit];
                [cb waitUntilCompleted];
                if (cb.status != MTLCommandBufferStatusCompleted || ((uint8_t *)dst.contents)[0] != frame) {
                    fprintf(stderr, "ERROR: GPU blit %u did not complete correctly (status %lu)\n",
                            frame, (unsigned long)cb.status);
                    return 1;
                }
            }
        }
        if (memcmp(src.contents, dst.contents, bytes)) { fputs("ERROR: GPU readback differs\n", stderr); return 1; }
        if (!sample("after_24_completed_blits", device)) return 1;
        if (!videoInterop(device)) return 77;
        puts("METAL_PREFLIGHT_OK: 24 completed blits; NV12 two-plane texture interop verified");
    }
    return 0;
}
