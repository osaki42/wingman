// Standalone native test. Simulate denied permissions without prompting or capturing.
#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#define CGPreflightScreenCaptureAccess() false
#define AXIsProcessTrusted() false
#import "observer.m"

int main(void) {
    @autoreleasepool {
        if (@available(macOS 12.3, *)) {
            WingDesktop *session = [WingDesktop new];
            assert(wing_focus_revision() == 0);
            [session start];
            uint64_t first = wing_focus_revision();
            assert(first > 0 && !session.stream && !session.latest && !session.ax);
            [session activated:nil];
            assert(wing_focus_revision() > first);
            CVPixelBufferRef pixels = NULL;
            assert(CVPixelBufferCreate(NULL, 16, 16, kCVPixelFormatType_32BGRA, NULL, &pixels) == 0);
            CMVideoFormatDescriptionRef format = NULL;
            assert(CMVideoFormatDescriptionCreateForImageBuffer(NULL, pixels, &format) == 0);
            CMSampleTimingInfo time = { kCMTimeInvalid, kCMTimeZero, kCMTimeInvalid };
            CMSampleBufferRef sample = NULL;
            assert(CMSampleBufferCreateReadyWithImageBuffer(NULL, pixels, format, &time, &sample) == 0);
            NSArray *attachments = (__bridge NSArray *)CMSampleBufferGetSampleAttachmentsArray(sample, true);
            NSMutableDictionary *info = attachments.firstObject;
            info[SCStreamFrameInfoStatus] = @(SCFrameStatusComplete);
            [session acceptSample:sample];
            assert(session.latest && session.frameRevision == 1);
            info[SCStreamFrameInfoStatus] = @(SCFrameStatusBlank);
            [session acceptSample:sample];
            assert(!session.latest && session.frameRevision == 1);
            CFRelease(sample);
            CFRelease(format);
            CVPixelBufferRelease(pixels);
            [session stop];
            [session activated:nil];
            assert(wing_focus_revision() == 0 && !session.latest);
        }
    }
    return 0;
}
