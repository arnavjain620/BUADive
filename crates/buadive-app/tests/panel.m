// Drives the real notch command field without showing it. Pass a folder to save pictures of it.
#import "../src/notch/panel.m"
static char *sent; static int closed;
static void on(int k,double x,double y,const char*t){ if(k==Submit) sent=strdup(t); if(k==Closed) closed++; }
static void shot(NSView *v, NSString *f){ if(!f) return; NSBitmapImageRep *r=[v bitmapImageRepForCachingDisplayInRect:v.bounds]; [v cacheDisplayInRect:v.bounds toBitmapImageRep:r]; [[r representationUsingType:NSBitmapImageFileTypePNG properties:@{}] writeToFile:f atomically:YES]; }
#define CHECK(c) do{ if(!(c)){ printf("FAIL line %d: %s\n",__LINE__,#c); bad++; } }while(0)
int main(int c,char**a){ @autoreleasepool { int bad=0; [NSApplication sharedApplication]; [NSApp setActivationPolicy:NSApplicationActivationPolicyProhibited];
 NSRect vis=NSScreen.screens.firstObject.visibleFrame; NSString *out=c>1?@(a[1]):nil;
 NSPanel *p=[[NSPanel alloc] initWithContentRect:NSMakeRect(NSMidX(vis)-110,NSMaxY(vis)-36,220,36) styleMask:NSWindowStyleMaskBorderless|NSWindowStyleMaskNonactivatingPanel backing:NSBackingStoreBuffered defer:NO];
 bua_attach(p,on); PersonalNotchView *v=current; [v makeEditor]; v.editor.alphaValue=0; v.editing=YES; [v alignEditor:p.frame screen:NSScreen.screens.firstObject];
 CHECK(NSHeight(v.editor.frame)==48); CHECK(!v.hint.hidden); shot(v.editor.contentView,[out stringByAppendingString:@"/1empty.png"]);
 [v.field insertText:@"Open Chrome" replacementRange:NSMakeRange(NSNotFound,0)]; CHECK(NSHeight(v.editor.frame)==48); CHECK(v.hint.hidden); shot(v.editor.contentView,[out stringByAppendingString:@"/2short.png"]);
 NSString *lng=@" then go to my email, find every message from this week that I have not answered, write a short friendly reply to each one, and show me the drafts before you send anything so I can check them. Also \"quote\" -- this.";
 double top=NSMaxY(v.editor.frame);
 [v.field insertText:lng replacementRange:NSMakeRange(NSNotFound,0)]; double h=NSHeight(v.editor.frame); printf("long input height %.0f\n",h); CHECK(h>100); CHECK(fabs(NSMaxY(v.editor.frame)-top)<1);
 CHECK(NSHeight(v.scroll.contentView.bounds)+1>=NSHeight([v.field.layoutManager usedRectForTextContainer:v.field.textContainer])); shot(v.editor.contentView,[out stringByAppendingString:@"/3long.png"]);
 NSString *before=v.field.string.copy; CHECK([before hasSuffix:@"\"quote\" -- this."]);
 for(int i=0;i<40;i++)[v.field insertText:lng replacementRange:NSMakeRange(NSNotFound,0)];
 double H=NSHeight(v.editor.frame); printf("huge input height %.0f of %.0f\n",H,NSHeight(vis)); CHECK(H<=NSHeight(vis)/2+1); CHECK(NSContainsRect(vis,v.editor.frame));
 NSRect caret=[v.field.layoutManager boundingRectForGlyphRange:NSMakeRange(v.field.layoutManager.numberOfGlyphs-1,1) inTextContainer:v.field.textContainer]; CHECK(NSMaxY(caret)<=NSMaxY(v.scroll.contentView.bounds)+1);
 v.field.string=before; [v.field didChangeText]; CHECK(NSHeight(v.editor.frame)==h);
 CHECK([v textView:v.field doCommandBySelector:@selector(insertNewlineIgnoringFieldEditor:)]==NO);
 CHECK([v textView:v.field doCommandBySelector:@selector(insertNewline:)]); CHECK(sent && !strcmp(sent,before.UTF8String)); CHECK(closed==1); CHECK(v.field.string.length==0&&!v.hint.hidden);
 v.editing=YES; [v.field insertText:@"x" replacementRange:NSMakeRange(NSNotFound,0)]; CHECK([v textView:v.field doCommandBySelector:@selector(cancelOperation:)]); CHECK(closed==2);
 v.editing=YES; [v alignEditor:p.frame screen:NSScreen.screens.firstObject]; CHECK(NSHeight(v.editor.frame)==48);
 printf(bad?"%d FAILED\n":"all editor checks passed\n",bad); return bad; }}
